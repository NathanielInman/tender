# Tender

Nano Banana image quota tracker, paid Gemini API Prepay wrapper, Waybar lamp, and GTK4 layer-shell drawer (`tender-board`).

## Crates

- `tender-core`: everything but the surfaces. `guard` (the checks before a purchase and the reservation), `ledger` (state, ledger, in-flight markers), `batch/` (manifest, job records, remote calls, collecting), `api` (one image), `http` (the only place that holds the key), `image_out`, `snapshot` (what every surface shows), `lamp`, `antigravity`, `waybar`. No Wayland/GTK4.
- `tender`: CLI and Waybar module. `args` is the strict parser; `tests/cli.rs` runs the binary against a fake API on loopback.
- `tender-board`: Linux GTK4 + `gtk4-layer-shell` drawer on `bar-anchor`'s shared drawer, look and widgets (`style.css` holds only tender's own widgets, in `@ba_` tokens), with headless Broadway screenshot support (`GDK_BACKEND=broadway tender-board --shot out.png [overview|ledger]`).

## Build and test

Check `free -g` has at least 16 GB available, then run under `lowprio`:

- `lowprio cargo fmt --all -- --check`
- `lowprio cargo test --workspace --locked`
- `lowprio cargo clippy --workspace --all-targets --locked -- -D warnings`
- `lowprio cargo build --workspace --release --locked`

## Money rules

- Change `state.json` only through `State::update`. Saving a copy loaded before a request undoes a lock or top-up made meanwhile.
- Every purchase goes through `guard::reserve`, and its guard lives until the real cost is in the ledger.
- Log a cost before doing anything else that can fail. A bookkeeping failure after a purchase is a warning, never a failed command: callers retry failures.
- A batch is submitted only after its record is on disk, and gets `collected_at` only when every billed image is saved.
- Errors a caller must act on differently carry an `error::Kind`; its number is the exit code and is documented in `--help`, README and the skill.
- API text is stored or printed only through `ApiClient::scrub`.

## Isolation

Set `TENDER_CONFIG_DIR`, `TENDER_STATE_DIR`, `TENDER_RUNTIME_DIR`, `TENDER_ANTIGRAVITY_BRAIN_DIR`, `XDG_RUNTIME_DIR`, `XDG_CONFIG_HOME` and `BAR_ANCHOR_RUNTIME_DIR` to test away from the live desktop. Without `XDG_RUNTIME_DIR` or `BAR_ANCHOR_RUNTIME_DIR` a test board tells every live drawer to hide and shares their mouse binds; without `XDG_CONFIG_HOME` it loads the live `~/.config/bar-anchor/style.css`. `TENDER_API_ROOT=http://127.0.0.1:<port>` points API calls at a local fake.

## Release

Bump `version` in `Cargo.toml`, write `docs/releases/<version>.md`, push, then push tag `v<version>`: `.github/workflows/release.yml` calls bar-anchor's shared release workflow, which builds the binaries and publishes the GitHub release. CI builds gtk4-layer-shell with bar-anchor's `gtk4-layer-shell` action.

## Notes

- Commits are conventional, atomic, with no `Co-Authored-By` trailer.
- Never use em dashes or en dashes anywhere in prose, docs, or comments.
- Enable the pre-push hook once per clone: `git config core.hooksPath .githooks`. It is a verbatim copy of bar-anchor's `tools/pre-push`: change it there and copy it over.
