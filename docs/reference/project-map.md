# Project maps

A **project map** describes one repository: the areas its code is divided into,
the concepts and features those areas implement, what the repository exposes to
other projects and consumes from them, and how it is built and run. It has two
halves, both committed in the repository:

- **Docs** under `docs/project/`, for people and agents to read.
- **One manifest**, `project-map.yaml`, which okena parses.

An agent writes the map by following okena's [`project-map` skill](#the-project-map-skill).
okena reads the map and never writes it
([ADR-0010](../decisions/0010-project-maps.md)).

## Layout

The map lives in the repository's knowledge root: the folder
`.okena/knowledge.yaml` names with `root:`, else `.okena/knowledge/` (see
[Projects](knowledge.md#projects)).

```text
<knowledge root>/
├── project-map.yaml           the manifest
└── docs/project/
    ├── overview.md            what the project is, how to run and test it
    ├── areas.md               one section per area
    ├── areas/<area-id>.md     an area too large for a section
    ├── concepts.md            one section per concept or feature
    └── delivery.md            CI/CD and infrastructure
```

The docs are ordinary knowledge docs, with `title`, `description` and `tags`
frontmatter, so they list in Harness → Library. The manifest sits outside the
kind folders, so it is never listed as a doc.

## The manifest

```yaml
version: 1
project:
  name: api
  description: The public HTTP API and the billing jobs behind it.
  doc: docs/project/overview.md
scanned:
  commit: "3f9a2c1d8e"
  at: "2026-09-13T10:00:00Z"
areas:
  - id: billing
    name: Billing
    description: Invoices, payment runs and the jobs that send them.
    paths: [src/billing/**, migrations/billing/**]
    doc: docs/project/areas/billing.md
concepts:
  - id: invoice
    description: A bill for one tenant's usage in one period.
    areas: [billing]
exposes:
  - type: http
    name: api.acme.com/v1
    areas: [billing]
consumes:
  - type: package
    name: "@acme/money"
ci:
  - name: test
    provider: github-actions
    files: [.github/workflows/test.yml]
infrastructure:
  - name: postgres
    kind: database
    files: [docker-compose.yml]
```

### Fields

| Field | Required | Meaning |
|---|---|---|
| `version` | yes | The manifest format; `1` |
| `project.name` | yes | The project's name |
| `project.description` | yes | What it is for, in one line |
| `project.doc` | no | The overview doc |
| `scanned.commit` | when `scanned` is present | The commit the map describes: 7 to 40 hex digits |
| `scanned.at` | when `scanned` is present | When it was written, as the agent wrote it (ISO 8601) |
| `areas[].id` | yes | Kebab-case, unique among areas |
| `areas[].name` | no | Display name; the id when unset |
| `areas[].description` | yes | What the area owns |
| `areas[].paths` | yes, at least one | Paths or globs relative to the repository root |
| `areas[].doc` | no | The area's doc |
| `concepts[].id` | yes | Kebab-case, unique among concepts |
| `concepts[].name` | no | Display name; the id when unset |
| `concepts[].description` | yes | One line |
| `concepts[].areas` | yes, at least one | Ids of the areas that implement it |
| `concepts[].doc` | no | The concept's doc |
| `exposes[]`, `consumes[]` `.type` | yes | An [interface type](#interface-types) |
| `exposes[]`, `consumes[]` `.name` | yes | The identifier the provider publishes |
| `exposes[]`, `consumes[]` `.description` | no | One line |
| `exposes[]`, `consumes[]` `.areas` | no | Ids of the areas that serve or use it |
| `ci[].name` | yes | The pipeline's name |
| `ci[].provider` | no | e.g. `github-actions` |
| `ci[].description` | no | One line |
| `ci[].files` | yes, at least one | The files that define it |
| `infrastructure[].name` | yes | The resource's name |
| `infrastructure[].kind` | no | Free text, e.g. `database`, `cache`, `bucket` |
| `infrastructure[].description` | no | One line |
| `infrastructure[].files` | no | The files that define or configure it |
| `links[].project` | yes | The other project, by its map's `project.name` |
| `links[].direction` | yes | `uses` or `used_by`, seen from this project |
| `links[].type`, `links[].name` | yes | The interface the link runs through |
| `links[].description` | no | One line |

Paths:

- **Docs:** every `doc` is relative to the knowledge root and names a `.md`
  file under `docs/`.
- **Everything else:** relative to the repository root, and `..` is not allowed.

Reading:

- Unknown keys are ignored, so a manifest with fields a newer okena added still
  reads.
- A `version` newer than okena understands is refused.
- Without `scanned`, whether the map is stale is unknown. The map is still
  valid.

### Interface types

Two projects are linked when one's `consumes` and the other's `exposes` carry
the same `type` and `name`. The `name` is therefore the identifier the provider
publishes, never a local alias.

| `type` | `name` |
|---|---|
| `http` | Host and base path without the scheme (`api.acme.com/v1`); for an internal service, its deployed service name and base path (`billing-api/v1`) |
| `grpc` | Fully qualified service (`acme.accounts.v1.AccountService`) |
| `graphql` | Host and path of the endpoint (`api.acme.com/graphql`) |
| `package` | Registry name (`@acme/money`) |
| `queue` | Queue name as the broker knows it |
| `topic` | Topic or exchange name as the broker knows it |
| `database` | Logical database name (`billing`) |
| `infra` | A shared resource, by the name it is provisioned under |

The same `type` and `name` may appear only once in `exposes`, and once in
`consumes`.

## Links

A project's links to other projects are written in its own map, on both sides
of each link, with no file above the projects
([ADR-0011](../decisions/0011-project-links-on-both-sides.md)).

```yaml
links:
  - project: acme-billing       # the other project's project.name
    direction: uses             # uses | used_by, seen from this project
    type: topic
    name: billing.invoice-issued
    description: Emails each issued invoice.
```

- **Both sides:** `uses` in the map of the project that uses the other,
  `used_by` in the other's, with the same `type` and `name`.
- **Names:** `project` resolves against each scanned map's `project.name`, then
  against okena project names.
- **Projects:** only repositories take part; worktrees and agent sessions are
  skipped, and a project without a valid map has no links.

okena also links projects on its own, and reads both sources together:

| Source | When |
|---|---|
| Matched | One project's `consumes` entry and another's `exposes` entry have the same `type` and `name`, and neither map lists the link |
| Confirmed | Matched, and listed under `links` |
| Found by scan | Listed under `links` with no matching `exposes` and `consumes` |

Beside the links:

- **One side only:** a link listed in only one of the two maps says which.
- **Unmatched:** a `consumes` entry no scanned project exposes, and no link
  accounts for. Usually the providing project is not scanned yet.
- **Unresolved:** a `links` entry whose `project` names no scanned project.

Two projects exposing the same thing each get a link from every consumer of it.

### Scanning links

**Scan links**, in a repository's info panel, starts one agent over that
repository and every other scanned repository.

- **Brief:** the `projects-scan` template, listing each repository with its path,
  its manifest and whether it is mapped, and pointing at the `project-map` skill.
- **What it writes:** each link it confirms, into both maps, plus missing
  `exposes` and `consumes`. A repository without a valid map is mapped first.
- **Where it runs:** `harness.agent_root`, else the parent folder of the first
  repository.
- **Refused:** fewer than two repositories, or a worktree or agent session among
  them.
- **Committing:** nothing.

## Map status

| Status | When |
|---|---|
| Not scanned | The project has no knowledge root, or its root has no `project-map.yaml` |
| Scanned | The manifest parses and passes every rule below |
| Invalid | The manifest exists and cannot be used; every problem found is reported, each with a fix |

An invalid `.okena/knowledge.yaml` also makes the map invalid, since the map's
location cannot be known.

### Problems

| Code | Meaning |
|---|---|
| `project_map_unreadable` | The manifest could not be read, or is not a file |
| `project_map_outside` | The manifest is a symlink that resolves outside the knowledge root |
| `project_map_too_large` | The manifest is over 1 MiB |
| `project_map_invalid` | Not YAML, not a mapping, no `version`, a missing required field, or an unknown `type` |
| `project_map_version` | A `version` newer than okena reads |
| `project_map_missing_field` | A required text is blank or a required list is empty |
| `project_map_invalid_id` | An area or concept id is not kebab-case |
| `project_map_duplicate_id` | Two areas, or two concepts, share an id |
| `project_map_unknown_area` | An `areas` entry names no area |
| `project_map_path_outside` | A path is absolute or uses `..` |
| `project_map_doc_path` | A `doc` is not a `.md` file under `docs/` |
| `project_map_invalid_commit` | `scanned.commit` is not 7 to 40 hex digits |
| `project_map_duplicate_interface` | The same `type` and `name` appears twice in one list |
| `project_map_self_link` | A link names the project's own `project.name` |
| `project_map_duplicate_link` | The same link is listed twice |

## Scanning

**Scan** in a repository's project info panel opens an agent session in the
repository, briefed from the `project-scan` template
([launch prompts](knowledge.md#flows)) and pointed at the `project-map` skill
by its absolute path.

- **Repositories only:** the panel offers Scan on a repository, never on a
  worktree, and the daemon refuses a worktree or an agent session.
- **Where it writes:** the repository's knowledge root, `root:` in
  `.okena/knowledge.yaml`, else `.okena/knowledge/`, which the agent creates if
  needed. A `.okena/knowledge.yaml` that is invalid, or whose `root:` leaves the
  repository, refuses the scan.
- **Label:** **Rescan** once a manifest exists, valid or not; **Scan** before.
- **Committing:** nothing. The map is left in the checkout to review.
- **Listed as:** a **scan** agent, as is a links scan's session.
- **Agent:** the one you pick, else `harness.agent_command`. Without an agent
  it refuses.

okena checks which starting point applies, and the brief says it through a
partial:

| Case | When | Partial |
|---|---|---|
| Update | The manifest is valid | `scan-update` |
| Repair | The manifest is invalid; its problems are listed | `scan-repair` |
| From docs | No manifest; `CLAUDE.md`, `AGENTS.md` or `docs/` is at the repository root | `scan-from-docs` |
| From code | None of the above | `scan-from-code` |

## As launch context

A map's entries can be handed to an agent from any launcher, as
[launch context](knowledge.md#launch-context).

- **Entries:** every area, concept, exposed and consumed interface, CI pipeline
  and infrastructure resource, each with its map id: `area:<id>`,
  `concept:<id>`, `exposes:<name>`, `consumes:<name>`, `ci:<name>`,
  `infrastructure:<name>`.
- **Path:** an area's or concept's `doc` under the knowledge root when it
  exists, else `project-map.yaml`.
- **Title and description:** the entry's name (or id) and description, as
  the launchers show them. An interface's description leads with its type. The
  brief lists only the kind, map id, title and path.
- **Invalid map:** contributes no entries.
- **Not scanned:** a chosen project with no map gets a hint row with **Scan**.
- **Current:** an edited map shows up in the next search, without restarting.

## In the info panel

A repository's project info panel has a **MAP** section; a worktree's does
not.

- **Status:** Not scanned, Scanned (with the short commit when the map records
  one), or Invalid with the first problem and its fix.
- **Scan / Rescan:** the launcher described under [Scanning](#scanning).
- **Contents**, from the manifest only:
  - the project's name and description;
  - **Areas**, with their paths;
  - **Concepts**, with the areas that implement them;
  - **Exposes** and **Consumes**, grouped by type, with the areas that serve or
    use each;
  - **CI/CD** pipelines, with provider and files;
  - **Infrastructure**, with kind and files.
- **Docs:** the project, an area or a concept with a `doc` opens that doc in
  Harness → Library, in the repository's knowledge root.
- **Refresh:** an open panel reads the map again every 3 seconds, so a scan's
  result shows up without reopening it.
- **LINKS:** what this project uses and what uses it, each with its source and
  a note when only one map lists it; what it consumes that no scanned project
  exposes; links naming no scanned project; and **Scan links**. It is read
  across every repository and refreshed with the map.

The read runs in the daemon and replies with the map's state and the key of the
knowledge root it came from, so a remote project's panel reads the same way as
a local one.

## The canvas

**Canvas** is a layout of the projects overview, beside its
[cards](projects-overview.md), chosen from the footer's layout menu or the
sidebar header's menu. It shows the
projects the overview shows, as map cards on an open canvas. The agents
overview has no canvas.

- **Cards:** each project's name and map status, then its areas as boxes with
  the concepts that live in each. A project without a valid map says so.
- **Edges:** each link is drawn from the area whose `consumes` entry names the
  interface to the area whose `exposes` entry does, and from the card when the
  map names no area. Colour gives the source: matched (muted), confirmed
  (green), found by scan (blue). A link listed in only one map is dashed.
  Labels show once zoomed in far enough.
- **Placement:** cards start in an automatic layout that puts linked projects
  next to each other. Drag a card to place it; **Auto layout** hands every card
  back to the automatic layout.
- **View:** drag the background or scroll to pan; ⌘-scroll (Ctrl-scroll) zooms
  around the pointer; **Fit** shows every card.
- **Selecting:** click a card to select it, shift-click to add to the selection.
  With two or more selected, **Scan links** starts a
  [links scan](#scanning-links) over exactly those projects.
- **Opening:** double-click a card to open that project in its column.
- **Per window:** card positions and the view are kept per window.
- **Refresh:** maps and links are read again every 3 seconds.

The pan/zoom transform and edge curves (`okena_core::canvas`) and the pointer's
drag state machine and edge painting (`views/canvas_kit.rs`) are shared with
the [agent studio](agent-studio.md).

## The `project-map` skill

What a map contains, and how an agent finds it, is prose in an Agent Skill
rather than code. A team can change it without an okena release.

- **Built in:** okena ships the skill at `skills/project-map/SKILL.md` and
  writes it into the [`okena-defaults` store](knowledge.md#the-okena-defaults-store)
  with the templates.
- **Resolution:** the first knowledge root with `skills/project-map/SKILL.md`,
  else the built-in, the same way
  [launch prompts resolve](knowledge.md#resolution). A scan names the copy it
  resolved: that root's file, or the one in `okena-defaults`.
- **Override:** the whole file is replaced, frontmatter included. An empty file
  falls back to the built-in.
- **Not rendered:** unlike a template, a skill has no `{placeholder}`s.

The skill tells the agent:

- **Starting points:** update an existing map in place. With no map, start
  from `CLAUDE.md`, `AGENTS.md`, READMEs and `docs/`. With neither, work from
  the code.
- **Output:** the layout and manifest above.
- **Committing:** not unless asked.

## Limits

| Limit | Value |
|---|---|
| Largest manifest read | 1 MiB |
