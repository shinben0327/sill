# The Rust hosts (Linux, Windows)

Rules for any agent working in this directory, on any machine. The repository's own `CLAUDE.md`
(the Mac app's) still holds; this adds the host's. Read the plan and the newest step file first:
docs/linux-host-plan.md, docs/windows-host-plan.md, `Scripts/steps.sh list`.

## The bar

- The iPhone and iPad app is never changed: everything a host sends must be something the App
  Store build already decodes (docs/COMPATIBILITY.md). Additive only.
- Mirror the Mac host: each module names the Swift type it follows, and keeps its rules and words.
- No upstream file is changed; only this directory and new files in `docs/`, so upstream merges
  stay clean.
- Platform code stays behind the traits in core (docs/windows-host-plan.md §3.1); `cfg(target_os)`
  only in the platform crates, and in core's `os` module for where the standard library itself
  differs. A version difference is detected at run time, in one place.

## Every change passes

```
cargo fmt
cargo clippy --all-targets -- -D warnings          # pedantic; and again with --features sound
cargo test
cargo doc --no-deps                                 # no warnings
scripts/headless-test.sh                            # on Linux with GNOME
scripts/container-test.sh 24.04                     # GNOME 46, when GNOME-facing code changes
scripts/windows-check.sh                            # core, media and Windows code for Windows
```

## Never

- Inject input into, lock, or change settings of the user's real desktop session. Tests that need
  a desktop run only in `scripts/headless-test.sh` (a private headless GNOME Shell) or a container
  or VM. Never lock the headless shell either (its lock hint could reach the real session).
- Install the extension or change GNOME settings for the user: give them the commands.
- Type a password, sudo, or any secret: the user enters those (suggest `! <command>`).
- Put the user's email, names of their networks, addresses or machine names in code, docs,
  commits or logs that leave the machine. Check `git log -p` for them before a push.
- Push a backup branch (`*-backup`, `*-before-squash`); push only the working branch to `origin`
  (the user's fork). Never push to `upstream`.

## How to work

- Commits: one considered commit per fix or feature (code, test and step note together), with a
  body that says what changed and why; amend follow-ups into it before pushing. The author is the
  user's git config.
- Notes go in this branch's step file in `docs/steps/`, never in `CLAUDE.md`.
- Ask the user only for decisions that are theirs; otherwise pick the sensible default, say so,
  and go on. Notify them only for a decision or a step they must take.
