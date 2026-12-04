# Shared agent panel

The Receipts companion is one local browser document per project. It lists the project's current agent attempts together, including concurrent attempts on the same provider. Each row identifies its task, attempt, workspace, goal, graph, role binding and handle generation. The session field is a display ordinal. Missing provider, model or session evidence appears as **Unknown**. Provider process result and authoritative acceptance have separate fields.

## Producer interface

`receipts_cli::panel::Panel::open(&Path, PublicId) -> Result<Panel, PanelError>` binds the publisher to one admitted project. Supply an existing canonical, owner-private `0700` directory dedicated to this view and outside worktrees, spool, output and D4 custody roots. The admitted controller owns project/root selection. Filesystem checks protect the private root under the existing HostDirectory trusted-owner model.

`Panel::publish(&self, &Snapshot, &[AttemptKey]) -> Result<PathBuf, PanelError>` takes a complete presentation frame. Supply the separately admitted keys from Core/State and confirmed Workspace identity. Each key includes project, goal, graph, task, attempt, workspace, role binding and handle generation. Use the same attempt ID and exact binding throughout an attempt. A new attempt has its own ID. A newer controller generation can reset presentation cursors after rehydration.

- `Snapshot` carries a nonzero project-wide controller generation, revision and UTC observation time in Unix milliseconds. Advance the revision on each publication within a generation. On restart, advance the generation and rebuild the frame from current authoritative facts. A skipped revision or generation change displays a history gap. Publish heartbeats while current facts remain available.
- `AttemptRow` carries a nonzero row revision, an optional locally allocated nonzero session ordinal unique within the project generation, typed runtime observation, lifecycle, acceptance and ordered activity. Reuse the ordinal only for the same bound attempt. Increment row revision for changed presentation facts. Carry forward an observed terminal outcome and any final acceptance for that attempt. Use optional observations for unobserved provider/model. A progress gap uses `ActivityKind::EvidenceUnavailable`.
- Populate `PublicId` solely from opted-in public identifiers and approved provider/model labels. It accepts up to 128 ASCII bytes in a restricted identifier grammar. No API field carries prompts, raw errors, command or tool content, login material, filesystem paths or native session identifiers. The publisher checks shape and scope. It relies on the trusted producer to supply the actual admitted identities and observations.
- Include any previously shown active attempt whose exact key remains admitted, including on a controller restart. An incomplete frame is refused and the previous frame stays available. The controller can withdraw keys, and finished rows can leave the bounded view.
- The publisher refuses foreign or unbound rows, duplicate identities, backward generations or revisions, reused revisions with changed row content, late or contradictory retained activities, and contradictory terminal facts. Within a generation an alias in the previous frame remains bound to that attempt during the transition, even when its row expires. The controller owns identity, alias and replay rules beyond the retained projection.

An accepted frame replaces `agents.html` atomically under the private `.agents.lock` and keeps mode `0600`. The HTML includes a bounded, allowlisted cursor record for reopen. One file contains all visible data. A validation error retains the previous document. A storage error around the rename may leave the new complete frame available, so re-open the snapshot to determine the current revision. These files have no authority over State, Runtime or Workspace.

Supply at most 32 recent activities per row. If an earlier segment is missing, retain original sequence numbers so the panel can show that gap. Every presented active row is kept; the publisher refuses an oversize frame instead of silently dropping an active row. It retains up to 32 finished rows from the last 24 hours as of publication. The generated document is capped at 4 MiB.

## Viewing and checking

Open the returned path as a local file in a browser. The document uses inline CSS and a hash-restricted script. It reloads the same document every two seconds while visible and idle, labels a snapshot stale after ten seconds and hides expired finished rows. Visible keyboard focus, text selection and open activity details defer automatic reload. When a focused activity row expires, focus returns to the page and hidden activity stops blocking reload. The **Refresh view** button reloads the snapshot. The page has no agent controls, external resources or network transport.

The test-only controlled publisher can make a sample for browser verification. Create a dedicated private directory outside worktrees, then run:

```sh
RECEIPTS_PANEL_FIXTURE_DIR=/absolute/private/directory \
RECEIPTS_PANEL_FIXTURE_STAGE=running \
cargo test --locked -p receipts-cli --test panel browser_publish_snapshot -- --ignored --exact
```

The test fixture publishes two distinct OpenAI-shaped presentation rows with unobserved models. Later stages exercise mixed providers and independent completion and acceptance. All fixture content is synthetic. Production snapshot producers, `SHOW_AGENT_PANEL` and the composed Host command surface follow the merged owner contracts.
