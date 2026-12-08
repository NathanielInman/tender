# Tender

**Fuel gauge for paid generation (Nano Banana, ElevenLabs, Suno, Meshy) and Prepay API dispenser for Wayland.**

Tender watches Antigravity's hidden 5-hour Nano Banana image quota from local transcripts, wraps paid Gemini API Prepay image calls behind an image-only model allowlist and `broker` (`NANO_BANANA_API_KEY`), records exact per-call spend from API token metadata, tracks the monthly credits of other generation services and when each refills, and puts a Nord lamp + GTK4 layer-shell drawer in Waybar.

## Features

- **Antigravity 5h fuel watch:** Scans `~/.t3/userdata/providers/antigravity/*/antigravity-acp/brain/*/.system_generated/logs/transcript.jsonl` (and `~/.gemini/antigravity/brain`) with an mtime-cached parser to estimate remaining capacity and capture exact `quotaResetTimeStamp` values on `429 QUOTA_EXHAUSTED`.
- **Ultra-first & image-only API wrapper (`tender gen`, `tender batch`):** Refuses paid API calls while Antigravity's Ultra 5h bucket still has included headroom (unless `--allow-paid` is passed), restricts models to `gemini-nano-banana-2.1`, `gemini-3.1-flash-lite-image`, `gemini-3.1-flash-image`, and `gemini-3-pro-image`, and reads only `NANO_BANANA_API_KEY` via `broker exec --request`. `tender batch` submits async Gemini Batch API jobs at 50% off standard pricing on `gemini-nano-banana-2.1` and `gemini-3.1-flash-lite-image`.
- **Exact Prepay ledger:** Computes dollar cost from `usage` / `usageMetadata` and logs it before the image is decoded or written, so a paid call always shows up. Every purchase is checked against the deposit together with calls in flight and batches not collected yet, and tender stops at the local cap, the kill-switch or `HTTP 402`.
- **Paid images are not thrown away:** An image that can't be written goes to `~/.local/state/tender/recovered/`, an existing file is kept unless you pass `--overwrite`, and a batch stays collectable until every image in it is saved. A submit whose answer got lost is recorded, and `tender batch recover` finds the batch instead of buying it again.
- **Monthly credits (`tender credits`):** Each `[credits.<name>]` table in `config.toml` is a subscription that refills on a day of the month. ElevenLabs and Meshy balances are read from their APIs through `broker` (`ELEVENLABS_API_KEY`, `MESHY_API_KEY`); others, like Suno, are reported with `tender credits set` by whoever just checked. Tender keeps every reading, spots refills (the balance rose), assumes the allowance is back once a reset passes unread, closes a cycle early when credits come back ahead of `reset_day`, flags a refill that is overdue, and suggests a new `reset_day` after two refills on another day. It never edits the config.
- **Agent skill (`skills/tender/SKILL.md`):** Guides coding sessions to exhaust Ultra `image-generator` first, then route paid image jobs through `tender batch` (and single paid fallbacks through `tender gen`).
- **Waybar lamp + GTK4 drawer (`tender-board`):** One state at a time in the bar (`idle`, `ok`, `low`, `cooldown`, `api-active` in Nord orange, `api-critical` in Nord red, `credits-wait` when a credit service is empty and refills soon, `credits-out` when one is empty for longer than `credit_long_wait_days`, or with `notify_mode = "full"` `credits-ready` while one has something left and `credits-spent` once all are, plus `locked`, and `error` when its state can't be read). Click opens the anchored `bar-anchor` drawer (`Overview`, `Resets` and `Ledger`, plus a detail view per credit service); middle-click toggles the API kill-switch; right-click opens AI Studio billing.

## Commands

```sh
tender bar                                   # Waybar JSON stream
tender toggle [--center]                     # Toggle GTK4 drawer
tender show [--center]                       # Open the drawer
tender status [--json]                       # Show 5h bucket + Prepay wallet
tender gen [-p|--prompt] "..." -o out.png    # Paid Gemini API generation via broker
  [--model gemini-nano-banana-2.1] [--ref img.png]... [--aspect 1:1] [--size 1K] [--tag name] [--allow-paid] [--overwrite] [--dry-run]
tender batch submit <manifest.jsonl|->       # Async batch (50% off NB 2.1 / Lite)
  [--model ...] [--size 1K] [--aspect 1:1] [--tag name] [--wait] [--allow-paid] [--overwrite] [--dry-run]
tender batch status [<id>] [--local]         # Poll remote or inspect local batch jobs
tender batch collect [<id>|--all]            # Save images and log discounted costs (default: all)
tender batch cancel <id>...                  # Ask the API to stop batches
tender batch recover [<id>]                  # Find batches whose submit was interrupted
tender batch discard <id> [--force]          # Stop tracking a batch
tender credits [--json]                      # Monthly credit services and their resets
tender credits read [<name>...]              # Read balances from the APIs (asks broker once)
  [--if-granted] [--quiet]                   #   --if-granted: only with a grant already live
tender credits set <name> --left N           # Record a balance someone checked (Suno)
  [--limit N] [--dl-left N] [--dl-limit N] [--next-reset <RFC 3339>] [--plan <name>]
tender credits spend <name> <credits>        # Record credits spent before the next reading
  [--downloads N] [--what <text>] [--tag <label>]
tender credits open <name>                   # Open the service's usage page
tender lock | unlock | lock-toggle           # API kill-switch
tender deposit <usd> [--reset-spent]         # Set Prepay deposit (optionally new cycle)
tender topup <usd>                           # Add USD to deposit and clear 402 block
tender record-spend <usd> --model <id>       # Log an external/manual API call
tender ledger [--limit N] [--all] [--json]   # View recent API calls
tender ledger --repair                       # Drop unreadable lines, keeping the original
tender open-billing                          # Open https://aistudio.google.com/billing
tender doctor                                # Check config, state, ledger, batches, broker and board
```

Exit codes: `0` done, `1` failed and nothing bought, `2` bad arguments, `3` bought but an image was refused or not saved, `4` outcome unknown (may have been bought), `5` refused by tender, `6` rate limited.

## Credits

```toml
# ~/.config/tender/config.toml
credit_read_every_mins = 15   # `tender bar` reads balances this often, only through a live grant
credit_long_wait_days = 7     # empty for longer than this turns the lamp red

[credits.elevenlabs]          # reader "elevenlabs": read from the API
allowance = 122600
reset_day = 28                # 1-31; a short month uses its last day
reset_time = "00:49"
reset_tz = "utc"              # or "local" (the default)
empty_below = 25              # at or below this counts as empty
url = "https://elevenlabs.io/app/subscription"
costs = [{ label = "one-shot", credits = 11 }, { label = "30 s bed", credits = 330 }]

[credits.suno]                # no reader: reported with `tender credits set suno`
allowance = 10000
downloads = 60
reset_day = 13
alert_on = "downloads"        # "both" (default), "credits" or "downloads": the meter that counts as empty

[credits.meshy]               # reader "meshy"
allowance = 3000
reset_day = 12
```

Where a reset time comes from, in order: the service's API (ElevenLabs reports its next reset), `reset_day`, and, when there is no `reset_day`, the day of the last refill tender saw. `tender bar` never asks broker for a grant: every `credit_read_every_mins` it runs `tender credits read --if-granted`, which reads only the services whose key already has a live grant (someone just used that service), so no window ever pops up. `r` in the drawer, its Read buttons and `tender credits read` ask once for every key they need.

## Lamp modes

`notify_mode` picks what the lamp is for. Either way, paid API trouble (`api-active`, `api-critical`) and `error` still take the lamp first.

```toml
notify_mode = "full"              # "empty" (the default) or "full"
notify_exclude = ["antigravity"]  # services the lamp leaves out; the drawer still shows them
```

**`empty`** warns when something runs out. Each empty service is listed with how long until it refills, the longest wait first. The lamp is red while one waits longer than `credit_long_wait_days`, and yellow when all of them refill sooner.

![Lamp in empty mode: EL 19d · SU 5d · ME 4d in red](docs/img/lamp-empty.png)

**`full`** nudges you to use monthly credits before they reset. While every watched service is spent or on cooldown the lamp is the dim spark alone. Once one has something left, the spark gives way to a green pill, styled like the paid API one, listing what is left of each allowance (`SU 41/60`, the way the API pill shows `$16/$100`), the one that refills soonest first. The tooltip says when each refills.

![Lamp in full mode with everything spent: the dim spark](docs/img/lamp-spent.png)

![Lamp in full mode with credits left: ME 2.1k/3k · SU 41/60 in a green pill](docs/img/lamp-ready.png)

The drawer gives each ready service a green line:

<img src="docs/img/drawer-full.png" alt="Drawer in full mode" width="412">

What counts as empty, in both modes, is `empty_below` on credits and a download count of 0, narrowed per service by `alert_on`. Suno's song credits always outlast its 60 downloads, so `alert_on = "downloads"` makes the lamp count its downloads (`SU 41/60` is 41 of 60 downloads left). `notify_exclude` takes `antigravity` or any `[credits.<key>]` key. Antigravity's 5-hour window rolls over all day, so in full mode it would keep the lamp green nonstop; leave it out unless you want that.

## Drawer

The drawer looks like every other bar-anchor drawer (Switchyard's palette and a monospace font), whatever Waybar's colors and font are. To restyle it, put GTK CSS in `~/.config/bar-anchor/style.css` for every drawer or in `~/.config/tender/style.css` for this one; edits apply to an open drawer as you save, and redefining an `@ba_` color there (`@define-color ba_accent #81a1c1;`) recolors everything that uses it. Its font can also come from `config.toml`:

```toml
[theme_sync]
font = "Iosevka"   # unset keeps the shared drawer font
```

Its keys are the ones every drawer shares: `1`-`3`, Tab and Shift+Tab switch tabs, and Esc steps back out of a service's detail view, then closes the drawer. Tender's own: `r` reads balances (only the open service's in its detail view), `l` locks or unlocks paid API calls, `b` opens billing, Backspace leaves a detail view. Letters never act with Ctrl, Alt or Super held, or again while held down.

## Install

Linux binaries for x86_64 and aarch64 are on the [releases page](https://github.com/NathanielInman/tender/releases). Both need `gtk4` and `gtk4-layer-shell` for the drawer. To build it yourself:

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

The lamp sets one class at a time on `#custom-tender`. For the two full-mode states, in Nord:

```css
#custom-tender.credits-ready {
  color: #a3be8c;
  background: rgba(163, 190, 140, 0.18);
  border: 1px solid rgba(163, 190, 140, 0.58);
  font-weight: 700;
}
#custom-tender.credits-spent { color: #616e88; }
```
