//! The Library's document editor.
//!
//! gpui-component's code editor over the file's source: rope-backed, with
//! tree-sitter highlighting, undo, soft wrap, IME and find — none of which
//! `SimpleInput` has. Markdown toggles between the source and today's preview;
//! any other text file is only ever the source.
//!
//! Saving goes through the daemon (`LibraryWrite`), whatever the origin's
//! type: it checks the path exactly as a read does and refuses a file that
//! changed on disk since it was read. A document with unsaved edits keeps its buffer while
//! another one is open, so clicking around never throws work away.

use crate::keybindings::SaveDocument;
use crate::theme::theme;
use crate::ui::tokens::{ui_text, ui_text_ms};
use crate::views::components::source_editor::{source_editor, sync_editor_colors};
use gpui::prelude::*;
use gpui::*;
use gpui_component::h_flex;
use gpui_component::input::{Editor, EditorState, InputEvent};
use okena_core::api::ActionRequest;
use std::collections::HashMap;

use super::markdown::MarkdownCache;
use super::HarnessPane;

/// Key context around the editor. `SaveDocument` is bound in it, so `cmd-s`
/// means nothing anywhere a document is not being edited.
pub const EDITOR_CONTEXT: &str = "HarnessEditor";

/// The editor's highlighting language for `path`. `text` where no grammar is
/// enabled.
pub(crate) fn language_for(path: &str) -> &'static str {
    let ext = std::path::Path::new(path)
        .extension()
        .map(|x| x.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "md" | "markdown" => "markdown",
        "yaml" | "yml" => "yaml",
        "sh" | "bash" | "zsh" => "bash",
        "json" => "json",
        "toml" => "toml",
        _ => "text",
    }
}

/// Whether `path` has a preview to toggle to.
pub(crate) fn is_markdown(path: &str) -> bool {
    language_for(path) == "markdown"
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EditorMode {
    Edit,
    Preview,
}

/// One opened file: what is on disk, and the buffer being edited over it.
pub(crate) struct DocumentBuffer {
    pub(crate) path: String,
    /// The file as last read or saved.
    saved: String,
    /// `saved`'s revision, handed back with a write.
    revision: String,
    /// Made on the first frame that shows the document: an input needs a
    /// window, and the read that fills it lands without one.
    input: Option<Entity<EditorState>>,
    pub(crate) mode: EditorMode,
    pub(crate) dirty: bool,
    pub(crate) saving: bool,
    pub(crate) save_error: Option<String>,
    preview: MarkdownCache,
}

impl DocumentBuffer {
    pub(crate) fn new(path: String, content: String, revision: String) -> Self {
        // Markdown opens as it reads; there is nothing else to show a script as.
        let mode = if is_markdown(&path) {
            EditorMode::Preview
        } else {
            EditorMode::Edit
        };
        Self {
            path,
            saved: content,
            revision,
            input: None,
            mode,
            dirty: false,
            saving: false,
            save_error: None,
            preview: MarkdownCache::default(),
        }
    }

    /// Whether the editor, rather than the preview, is showing.
    pub(crate) fn editing(&self) -> bool {
        self.mode == EditorMode::Edit || !is_markdown(&self.path)
    }

    /// The buffer's text: the input's once it exists, else the file's.
    fn text(&self, cx: &App) -> SharedString {
        match &self.input {
            Some(input) => input.read(cx).value(),
            None => self.saved.clone().into(),
        }
    }
}

/// Every buffer a view holds, keyed by root key and path: the open document,
/// plus any other with unsaved edits.
#[derive(Default)]
pub(crate) struct Documents {
    buffers: HashMap<(String, String), DocumentBuffer>,
}

impl Documents {
    fn key(root: &str, path: &str) -> (String, String) {
        (root.to_string(), path.to_string())
    }

    pub(crate) fn get(&self, root: &str, path: &str) -> Option<&DocumentBuffer> {
        self.buffers.get(&Self::key(root, path))
    }

    pub(crate) fn get_mut(&mut self, root: &str, path: &str) -> Option<&mut DocumentBuffer> {
        self.buffers.get_mut(&Self::key(root, path))
    }

    pub(crate) fn insert(&mut self, root: &str, buffer: DocumentBuffer) {
        self.buffers.insert(Self::key(root, &buffer.path), buffer);
    }

    pub(crate) fn remove(&mut self, root: &str, path: &str) {
        self.buffers.remove(&Self::key(root, path));
    }

    /// Stop showing `path`: its buffer goes, unless it holds edits that would
    /// be lost with it.
    pub(crate) fn leave(&mut self, root: &str, path: &str) {
        if !self.is_dirty(root, path) {
            self.remove(root, path);
        }
    }

    pub(crate) fn is_dirty(&self, root: &str, path: &str) -> bool {
        self.get(root, path).is_some_and(|b| b.dirty)
    }

    /// Follow a renamed file: its buffer, edits included, moves to `to`.
    pub(crate) fn rename(&mut self, root: &str, from: &str, to: &str) {
        if let Some(mut buffer) = self.buffers.remove(&Self::key(root, from)) {
            buffer.path = to.to_string();
            self.insert(root, buffer);
        }
    }

    /// The buffer an editor input belongs to. Looked up by the input rather
    /// than by path, so a rename does not cut an open editor off its buffer.
    fn by_input_mut(&mut self, input: &Entity<EditorState>) -> Option<&mut DocumentBuffer> {
        self.buffers
            .values_mut()
            .find(|b| b.input.as_ref() == Some(input))
    }
}

impl HarnessPane {
    /// Origin key and path of the document the Library is showing.
    fn open_document_key(&self) -> Option<(String, String)> {
        Some((
            self.library.root_key.clone().unwrap_or_default(),
            self.library.selected.clone()?,
        ))
    }

    /// The document the Library is showing, once it has loaded.
    pub(super) fn open_buffer(&self) -> Option<&DocumentBuffer> {
        let (root, path) = self.open_document_key()?;
        self.library.documents.get(&root, &path)
    }

    /// Give the open document its input, the first frame it is shown.
    pub(super) fn ensure_document_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((root, path)) = self.open_document_key() else {
            return;
        };
        let Some(buffer) = self.library.documents.get_mut(&root, &path) else {
            return;
        };
        sync_editor_colors(cx);
        if buffer.input.is_some() {
            return;
        }
        let saved = buffer.saved.clone();
        let language = language_for(&path);
        let input = cx.new(|cx| source_editor(language, window, cx).default_value(saved));
        buffer.input = Some(input.clone());
        cx.subscribe(
            &input,
            move |this: &mut Self, input, event: &InputEvent, cx| {
                if !matches!(event, InputEvent::Change) {
                    return;
                }
                let value = input.read(cx).value();
                if let Some(buffer) = this.library.documents.by_input_mut(&input) {
                    let dirty = buffer.saved.as_str() != value.as_ref();
                    if dirty != buffer.dirty {
                        buffer.dirty = dirty;
                        cx.notify();
                    }
                }
            },
        )
        .detach();
    }

    /// Write the open document's buffer back to its file.
    pub(super) fn save_document(&mut self, cx: &mut Context<Self>) {
        let Some((root, path)) = self.open_document_key() else {
            return;
        };
        let Some(buffer) = self.library.documents.get_mut(&root, &path) else {
            return;
        };
        if buffer.saving {
            return;
        }
        let content = buffer.text(cx).to_string();
        if content == buffer.saved {
            return;
        }
        buffer.saving = true;
        buffer.save_error = None;
        let revision = buffer.revision.clone();
        cx.notify();

        let action = ActionRequest::LibraryWrite {
            root: (!root.is_empty()).then(|| root.clone()),
            path: path.clone(),
            content: content.clone(),
            revision,
        };
        let client = self.client.clone();
        cx.spawn(async move |this, cx| {
            let result = smol::unblock(move || {
                client
                    .post_action(action)
                    .and_then(|v| v.ok_or_else(|| "Missing save result".to_string()))
                    .and_then(|v| {
                        v.get("revision")
                            .and_then(|r| r.as_str())
                            .map(str::to_string)
                            .ok_or_else(|| "Unexpected save result".to_string())
                    })
            })
            .await;

            cx.update(|cx| {
                let _ = this.update(cx, |this, cx| {
                    let saved = result.is_ok();
                    // Reverted while the write was in flight: nothing to update.
                    let Some(buffer) = this.library.documents.get_mut(&root, &path) else {
                        return;
                    };
                    buffer.saving = false;
                    match result {
                        Ok(revision) => {
                            buffer.dirty = buffer.text(cx).as_ref() != content.as_str();
                            buffer.saved = content;
                            buffer.revision = revision;
                        }
                        Err(e) => buffer.save_error = Some(e),
                    }
                    // A knowledge entry's title, description and tags come
                    // from its frontmatter, and a freeform document's title
                    // from its heading: the save may have changed either. A
                    // spec's name is its folder, which a save cannot change.
                    if saved
                        && this.library.open_type()
                            != Some(okena_core::library::OriginType::Spec)
                    {
                        this.refresh_library(cx);
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// Drop the open document's edits and read the file again.
    fn revert_document(&mut self, cx: &mut Context<Self>) {
        let Some((root, path)) = self.open_document_key() else {
            return;
        };
        self.library.documents.remove(&root, &path);
        self.open_library_file(path, cx);
    }

    fn set_document_mode(
        &mut self,
        mode: EditorMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((root, path)) = self.open_document_key() else {
            return;
        };
        let Some(buffer) = self.library.documents.get_mut(&root, &path) else {
            return;
        };
        buffer.mode = mode;
        // Switching to Edit means typing next.
        if mode == EditorMode::Edit
            && let Some(input) = buffer.input.clone()
        {
            input.update(cx, |input, cx| input.focus(window, cx));
        }
        cx.notify();
    }

    /// Save state, Revert, Save and the Edit/Preview toggle, for the right of
    /// the document header.
    pub(super) fn render_document_controls(
        &self,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let Some(buffer) = self.open_buffer() else {
            return Vec::new();
        };
        let t = theme(cx);
        let ids = ["library-doc-revert", "library-doc-save"];
        let mut controls = Vec::new();
        let state = if buffer.saving {
            Some(("Saving…", t.text_muted))
        } else if buffer.dirty {
            Some(("Unsaved", t.warning))
        } else {
            None
        };
        if let Some((label, color)) = state {
            controls.push(
                div()
                    .flex_shrink_0()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(color))
                    .child(label)
                    .into_any_element(),
            );
        }
        if (buffer.dirty || buffer.save_error.is_some()) && !buffer.saving {
            controls.push(self.small_button(
                ids[0],
                "Revert",
                cx.listener(move |this, _, _window, cx| this.revert_document(cx)),
                cx,
            ));
        }
        if buffer.dirty && !buffer.saving {
            controls.push(self.small_button(
                ids[1],
                "Save",
                cx.listener(move |this, _, _window, cx| this.save_document(cx)),
                cx,
            ));
        }
        if is_markdown(&buffer.path) {
            controls.push(self.render_mode_toggle(buffer.mode, cx));
        }
        controls
    }

    fn render_mode_toggle(
        &self,
        current: EditorMode,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = theme(cx);
        let segment = |mode: EditorMode, label: &'static str, cx: &mut Context<Self>| {
            let selected = mode == current;
            div()
                .id(SharedString::from(format!("library-doc-{label}")))
                .cursor_pointer()
                .px(px(10.0))
                .py(px(3.0))
                .rounded(px(3.0))
                .text_size(ui_text_ms(cx))
                .when(selected, |d| {
                    d.bg(rgb(t.bg_hover)).text_color(rgb(t.text_primary))
                })
                .when(!selected, |d| {
                    d.text_color(rgb(t.text_muted))
                        .hover(|s| s.text_color(rgb(t.text_primary)))
                })
                .child(label)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        this.set_document_mode(mode, window, cx);
                    }),
                )
        };
        h_flex()
            .flex_shrink_0()
            .p(px(2.0))
            .gap(px(2.0))
            .rounded(px(4.0))
            .bg(rgb(t.bg_secondary))
            .child(segment(EditorMode::Edit, "Edit", cx))
            .child(segment(EditorMode::Preview, "Preview", cx))
            .into_any_element()
    }

    /// The editor filling the document column. `None` until the input exists,
    /// which is the frame after the read lands.
    pub(super) fn render_document_editor(
        &self,
        buffer: &DocumentBuffer,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let input = buffer.input.as_ref()?;
        let t = theme(cx);
        Some(
            div()
                .id("library-document-editor")
                .key_context(EDITOR_CONTEXT)
                .on_action(cx.listener(move |this, _: &SaveDocument, _window, cx| {
                    this.save_document(cx);
                }))
                .flex_1()
                .min_h_0()
                .w_full()
                .child(
                    Editor::new(input)
                        .appearance(false)
                        .h_full()
                        .px(px(20.0))
                        .py(px(14.0))
                        .text_size(ui_text(13.0, cx))
                        .text_color(rgb(t.text_primary)),
                )
                .into_any_element(),
        )
    }

    /// The buffer, edits included, as formatted Markdown.
    pub(super) fn render_document_preview(
        &self,
        buffer: &DocumentBuffer,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let text = buffer.text(cx);
        let doc = buffer.preview.get(&text, theme(cx).is_dark());
        self.render_markdown_blocks(&doc, cx)
    }

    /// `●` before a tree row whose document holds unsaved edits.
    pub(super) fn unsaved_marker(&self, path: &str) -> Option<&'static str> {
        self.library
            .documents
            .is_dirty(self.library.root_key.as_deref().unwrap_or_default(), path)
            .then_some("● ")
    }
}

#[cfg(test)]
mod tests {
    // Not `use super::*`: the gpui glob would shadow `#[test]` with
    // `gpui::test`, which expands into itself forever.
    use super::{DocumentBuffer, Documents, EditorMode, is_markdown, language_for};

    #[test]
    fn files_get_the_grammar_their_extension_names() {
        assert_eq!(language_for("openspec/changes/x/proposal.md"), "markdown");
        assert_eq!(language_for("docs/README.MD"), "markdown");
        assert_eq!(language_for("openspec/changes/x/.openspec.yaml"), "yaml");
        assert_eq!(language_for("skills/release/run.sh"), "bash");
        assert_eq!(language_for("templates/x.json"), "json");
        // No grammar: still editable, just unhighlighted.
        assert_eq!(language_for("Makefile"), "text");
        assert!(is_markdown("a.md") && !is_markdown("a.yaml"));
    }

    #[test]
    fn markdown_opens_in_preview_and_everything_else_in_the_editor() {
        let md = DocumentBuffer::new("a.md".into(), "# A".into(), "r".into());
        assert_eq!(md.mode, EditorMode::Preview);
        assert!(!md.editing());
        let sh = DocumentBuffer::new("run.sh".into(), "echo".into(), "r".into());
        assert!(sh.editing());
    }

    #[test]
    fn leaving_a_document_keeps_it_only_while_it_has_unsaved_edits() {
        let mut docs = Documents::default();
        docs.insert(
            "store:eng",
            DocumentBuffer::new("a.md".into(), "a".into(), "r".into()),
        );
        docs.insert(
            "store:eng",
            DocumentBuffer::new("b.md".into(), "b".into(), "r".into()),
        );
        docs.get_mut("store:eng", "b.md").unwrap().dirty = true;

        docs.leave("store:eng", "a.md");
        docs.leave("store:eng", "b.md");
        assert!(docs.get("store:eng", "a.md").is_none());
        assert!(docs.is_dirty("store:eng", "b.md"));
        // The same path in another root is another document.
        assert!(!docs.is_dirty("store:other", "b.md"));
    }
}
