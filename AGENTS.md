# Tender

Nano Banana image quota tracker, paid Gemini API Prepay wrapper, Waybar lamp, and GTK4 layer-shell drawer (`tender-board`).

## Crates

- `tender-core`: XDG paths, TOML config, image-only model allowlist and token pricing, cached Antigravity transcript scanner, Prepay state and JSONL spend ledger, Gemini Interactions API client (`NANO_BANANA_API_KEY`), Waybar lamp formatter, and Waybar stylesheet parser. No Wayland/GTK4.
- `tender`: CLI, `broker` wrapper for `tender gen`, and Waybar custom module (`bar`, `toggle`, `show`, `gen`, `status`, `lock`, `unlock`, `lock-toggle`, `deposit`, `topup`, `record-spend`, `ledger`, `open-billing`, `doctor`).
- `tender-board`: Linux GTK4 + `gtk4-layer-shell` drawer anchored via `bar-anchor`, with headless Broadway screenshot support (`GDK_BACKEND=broadway tender-board --shot out.png [overview|ledger]`).

## Build and test

Check `free -g` has at least 16 GB available, then run under `lowprio`:

- `lowprio cargo fmt --all -- --check`
- `lowprio cargo test --workspace --locked`
- `lowprio cargo clippy --workspace --all-targets --locked -- -D warnings`
- `lowprio cargo build --workspace --release --locked`

## Isolation

Set `TENDER_CONFIG_DIR`, `TENDER_STATE_DIR`, `TENDER_RUNTIME_DIR`, and `TENDER_ANTIGRAVITY_BRAIN_DIR` to test against isolated directories without touching the live desktop setup.

## Notes

- Commits are conventional, atomic, with no `Co-Authored-By` trailer.
- Never use em dashes or en dashes anywhere in prose, docs, or comments.
- Enable the pre-push hook once per clone: `git config core.hooksPath .githooks`.
