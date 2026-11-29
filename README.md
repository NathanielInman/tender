# Tender

**Nano Banana fuel gauge and Prepay API dispenser for Wayland.**

Tender watches Antigravity's hidden 5-hour Nano Banana image quota from local transcripts, wraps paid Gemini API Prepay image calls behind an image-only model allowlist and `broker` (`NANO_BANANA_API_KEY`), records exact per-call spend from API token metadata, and puts a Nord lamp + GTK4 layer-shell drawer in Waybar.

## Features

- **Antigravity 5h fuel watch:** Scans `~/.t3/userdata/providers/antigravity/*/antigravity-acp/brain/*/.system_generated/logs/transcript.jsonl` (and `~/.gemini/antigravity/brain`) with an mtime-cached parser to estimate remaining capacity and capture exact `quotaResetTimeStamp` values on `429 QUOTA_EXHAUSTED`.
- **Image-only API wrapper (`tender gen`):** Only allows `gemini-nano-banana-2.1`, `gemini-3.1-flash-lite-image`, `gemini-3.1-flash-image`, and `gemini-3-pro-image`. Reads only `NANO_BANANA_API_KEY` (auto-wrapping with `broker exec --request`) so text/reasoning compute models and `GEMINI_API_KEY` are never touched.
- **Exact Prepay saturation ledger:** Computes dollar cost directly from `usage` (`total_input_tokens`, `output_tokens_by_modality`, `total_thought_tokens`, `service_tier`), tracks `$spent / $deposit`, and halts immediately on local cap, kill-switch lock, or `HTTP 402`.
- **Waybar lamp + GTK4 drawer (`tender-board`):** Six clear states in the bar (`idle`, `ok`, `low`, `cooldown`, `api-active` in Nord orange, `api-critical` in Nord red, plus `locked`). Click opens the anchored `bar-anchor` drawer (`Overview` and `Ledger`); middle-click toggles the API kill-switch; right-click opens AI Studio billing.

## Commands

```sh
tender bar                                   # Waybar JSON stream
tender toggle [--center]                     # Toggle GTK4 drawer
tender status [--json]                       # Show 5h bucket + Prepay wallet
tender gen --prompt "..." --out out.png      # Paid Gemini API generation via broker
  [--model gemini-nano-banana-2.1] [--ref img.png]... [--aspect 1:1] [--size 1K] [--tag name]
tender lock | unlock | lock-toggle           # API kill-switch
tender deposit <usd> [--reset-spent]         # Set Prepay deposit (optionally new cycle)
tender topup <usd>                           # Add USD to deposit and clear 402 block
tender record-spend <usd> --model <id>       # Log an external/manual API call
tender ledger [--limit N] [--all] [--json]   # View recent API calls
tender open-billing                          # Open https://aistudio.google.com/billing
tender doctor                                # Check config, brains, broker key, and board
```

## Build and install

```sh
sudo pacman -S --needed gtk4 gtk4-layer-shell
cargo build --workspace --release --locked
install -Dm755 target/release/tender target/release/tender-board -t ~/.local/bin/
```

## Waybar

```jsonc
"custom/tender": {
  "exec": "~/.local/bin/tender bar",
  "restart-interval": 5,
  "return-type": "json",
  "on-click": "~/.local/bin/tender toggle",
  "on-click-middle": "~/.local/bin/tender lock-toggle",
  "on-click-right": "~/.local/bin/tender open-billing",
  "tooltip": true
}
```
