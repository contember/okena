---
name: wireframe-create
description: Brief an agent to draw a wireframe of a UI change and get it reviewed in okena before the UI is built
for: wireframe-create
model: opus
---
Draw a wireframe of {title} so a person can review the UI before anyone builds it.

{work}{note}

1. Read what the change asks for (the proposal and design of the OpenSpec change when there is one, else the ticket) and the screens the repository already has, so the wireframe looks like this product.
2. Draw each screen. When the `openpencil` MCP server is available (the OpenPencil app runs on this machine), draw it there: build from the repository's UI kit when it has one (render its components with `render`, bring its tokens in with `import_design_tokens`) and check each screen with `lint`. Without it, write each screen as one self-contained React component (`.jsx`) using the repository's components, and render a PNG of it when you can (a headless browser); a `.jsx` alone is enough to register.
3. Save the screens in `{design_dir}/`: `<screen>.png`, `<screen>.jsx`, and `<screen>.pen` when you have an OpenPencil document. Name screens like files: `login`, `settings-billing`.
4. Register them with `okena_wireframe_register`: a `title`, `root` (the absolute path of that folder), `change` (`{change}`, when there is one) and `screens`, each with its `name` and the `image`, `source` and `pen` file it has. This puts the wireframe in review, and okena shows it to the person with Approve and Request changes.
5. Wait for the review: do not build the UI meanwhile. Report it with `okena_report_status` (state `ready_for_review`, status `waiting on wireframe review`), so okena lists it under what needs the person. okena tells you when it is approved, or what to change. To revise, save the new screens over the old ones and register again with the wireframe's `id`: that is its next revision, in review again. `okena_wireframe_status` says where it stands and what was asked.{relay}

{>reporting}
