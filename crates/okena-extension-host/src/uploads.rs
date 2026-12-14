//! Staging files and screenshots uploaded through an extension action's form.
//!
//! Clients encode a picked, dropped or clipboard-pasted file as a `data:` URI
//! in `ExtensionRunAction.inputs` so it works identically against local and
//! remote daemons. Before calling the WASM guest, the host writes the bytes
//! into `<profile>/extensions/data/<id>/uploads/` and hands the guest the
//! daemon-local path.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use okena_core::extension::{
    ExtActionDef, InputKind, decode_file_input, is_image_filename_or_mime,
};

use crate::store::{now_ms, write_atomic};

/// Keep at most this many staged uploads per extension; older ones are pruned.
const MAX_CACHED_UPLOADS: usize = 32;

static UPLOAD_SEQ: AtomicU64 = AtomicU64::new(1);

/// Rewrites `data:` file/image inputs into staged file paths under `uploads_dir`.
/// Plain strings (empty optional fields or CLI-supplied paths) pass through.
pub fn stage_action_inputs(
    uploads_dir: Option<&Path>,
    actions: &[ExtActionDef],
    action_id: &str,
    inputs: &[(String, String)],
) -> Result<Vec<(String, String)>, String> {
    let action_def = actions.iter().find(|a| a.id == action_id);
    let mut staged = Vec::with_capacity(inputs.len());

    for (key, raw_value) in inputs {
        let declared_kind = action_def
            .and_then(|a| a.inputs.iter().find(|i| &i.key == key))
            .map(|i| i.kind);
        let is_file_field = matches!(declared_kind, Some(InputKind::File | InputKind::Image));

        if !is_file_field || raw_value.trim().is_empty() {
            staged.push((key.clone(), raw_value.clone()));
            continue;
        }

        let Some(decoded) = decode_file_input(raw_value)? else {
            // A plain path passed by the CLI or a test.
            if declared_kind == Some(InputKind::Image)
                && !is_image_filename_or_mime(raw_value, "")
            {
                return Err(format!("`{key}` expects an image file"));
            }
            staged.push((key.clone(), raw_value.clone()));
            continue;
        };

        if declared_kind == Some(InputKind::Image)
            && !is_image_filename_or_mime(&decoded.filename, &decoded.mime)
        {
            return Err(format!(
                "`{key}` expects an image, got `{}` ({})",
                decoded.filename, decoded.mime
            ));
        }

        let Some(dir) = uploads_dir else {
            return Err("this extension instance has no uploads directory configured".into());
        };
        let seq = UPLOAD_SEQ.fetch_add(1, Ordering::Relaxed);
        let filename = format!("{}-{seq}-{}", now_ms(), decoded.filename);
        let target = dir.join(filename);
        write_atomic(&target, &decoded.bytes)?;
        prune_old_uploads(dir);
        staged.push((key.clone(), target.to_string_lossy().into_owned()));
    }

    Ok(staged)
}

fn prune_old_uploads(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<_> = entries
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .map(|e| e.path())
        .collect();
    if files.len() <= MAX_CACHED_UPLOADS {
        return;
    }
    // Filenames begin with `<epoch_ms>-<seq>-`, so lexical order is chronological.
    files.sort();
    let remove_count = files.len().saturating_sub(MAX_CACHED_UPLOADS);
    for old in files.into_iter().take(remove_count) {
        let _ = std::fs::remove_file(old);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use okena_core::extension::{ExtInput, encode_file_input};

    fn sample_actions() -> Vec<ExtActionDef> {
        vec![ExtActionDef {
            id: "drop_ui".into(),
            label: "Drop UI".into(),
            description: String::new(),
            destructive: false,
            inputs: vec![
                ExtInput {
                    key: "screenshot".into(),
                    label: "Screenshot".into(),
                    kind: InputKind::Image,
                    required: true,
                    default: None,
                    placeholder: None,
                    options: vec![],
                },
                ExtInput {
                    key: "attachment".into(),
                    label: "Attachment".into(),
                    kind: InputKind::File,
                    required: false,
                    default: None,
                    placeholder: None,
                    options: vec![],
                },
                ExtInput {
                    key: "note".into(),
                    label: "Note".into(),
                    kind: InputKind::Text,
                    required: false,
                    default: None,
                    placeholder: None,
                    options: vec![],
                },
            ],
            agent: None,
            agent_callable: false,
        }]
    }

    #[test]
    fn stages_encoded_images_and_rejects_non_images_on_image_fields() {
        let dir = tempfile::tempdir().expect("tempdir");
        let actions = sample_actions();
        let png = encode_file_input("image/png", "shot.png", b"\x89PNG\r\n\x1a\n").expect("encode");
        let staged = stage_action_inputs(
            Some(dir.path()),
            &actions,
            "drop_ui",
            &[
                ("screenshot".into(), png),
                ("note".into(), "data:text/plain;base64,aGk=".into()),
            ],
        )
        .expect("stages");

        let shot_path = Path::new(&staged[0].1);
        assert!(shot_path.starts_with(dir.path()));
        assert_eq!(std::fs::read(shot_path).expect("read"), b"\x89PNG\r\n\x1a\n");
        // Text fields are never decoded even if they happen to start with `data:`.
        assert_eq!(staged[1].1, "data:text/plain;base64,aGk=");

        let txt = encode_file_input("text/plain", "notes.txt", b"hello").expect("encode");
        let err = stage_action_inputs(
            Some(dir.path()),
            &actions,
            "drop_ui",
            &[("screenshot".into(), txt.clone())],
        )
        .expect_err("non-image rejected");
        assert!(err.contains("expects an image"), "{err}");

        // A generic `file` input accepts any file.
        let ok = stage_action_inputs(
            Some(dir.path()),
            &actions,
            "drop_ui",
            &[("attachment".into(), txt)],
        )
        .expect("file input staged");
        assert_eq!(std::fs::read(&ok[0].1).expect("read"), b"hello");
    }
}
