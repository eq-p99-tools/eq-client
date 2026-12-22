# Changelog fragments

A pull request records its changelog entry here, in a file of its own, and
never edits `CHANGELOG.md`. Two pull requests then never conflict over the
changelog, so a pull request whose code doesn't overlap main can merge without
another merge of main.

## Adding an entry

Add one UTF-8 Markdown file in `changelog.d/`. Use `<name>.feature.md` for
new features, `<name>.fix.md` for fixes and `<name>.md` for other changes.
Write the same bullets you would put under Unreleased in `CHANGELOG.md`.
Start each bullet with `- ` and indent its continuation lines by two spaces.

```markdown
- Swim in slime and Velious water as the Titanium program does (checklist
  6.483d).
  - **Breaking:** ...
```

Name the file after the checklist label and a short slug, for example
`6.650-ship-deck-collision.md`, or a short slug alone when there is no label.
Keep the filename unique across this folder and `archive/`. Edit your own
pending fragment when needed. Leave archived fragments unchanged.

The Release notes pull request check uses the shared Towncrier workflow.
The release draft draws from both pending and archived fragments. Moving
a file into the archive keeps it available without counting it twice.

## Folding

From time to time a maintainer folds pending fragments into `CHANGELOG.md`,
newest first, in a pull request of its own. Start with a clean changelog and
committed fragments. Preview the list with `--check`, then run the fold.

```console
python3 contrib/fold-changelog.py --check
python3 contrib/fold-changelog.py
```

Review and commit the staged changelog and the moves into `changelog.d/archive/`.
The next fold reads only the pending files in this directory.
