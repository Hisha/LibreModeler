# LibreModeler agent instructions

## Source of direction

Read DESIGN.md and the active assignment before making changes. Follow existing repository instructions and preserve user changes. This pack supplies planning documents. Inspect the actual working tree before assuming code or tooling exists.

## Working on an assignment

- Work on the requested assignment only. Verify its dependencies using their progress and evidence.
- Maintain its assignment-progress.md throughout the work. Record plans, actual results, decisions and blockers so a later session can resume.
- Use the assigned acceptance criteria and run applicable tests. Record exact commands and outcomes in the assignment evidence directory.
- Make routine implementation choices within the design without asking for approval. Escalate material design changes, destructive actions and new external access requirements.
- Keep credentials, private references and machine-specific configuration out of committed files and logs.
- Do not claim tests passed when prerequisites are missing. Mark required unverified checks as incomplete and explain the blocker.
- Do not overwrite unrelated files, reset the working tree, publish or push changes without explicit authorization.

## Engineering conventions

Use Rust for the core and Python for the Blender bridge. Preserve provider and backend boundaries. Keep Linux and Windows paths portable. Use original or authorized fixtures and record provenance.

Run the applicable formatting, lint and test checks documented by the project. Keep generated large assets reproducible and document any excluded artifacts.

## Handoff

At the end of the assignment, summarize changes, verification, limitations and the next eligible assignment. Stop unless the user explicitly asks to continue.
