---
name: tender
description: Generate images with Nano Banana and check Antigravity 5h image quota or Gemini API Prepay spend through the tender CLI. Use whenever generating game art, sprites, icons, tiles, or illustrations, hitting a 429 image quota reset, batching multiple images, or checking Nano Banana quota and API spend.
---

# tender

`tender` monitors Antigravity's 5h Ultra image quota and dispenses paid Gemini API Prepay image generation via `broker` (`NANO_BANANA_API_KEY`), keeping spend logged and capped to Nano Banana image models only.

Because `tender` cannot invoke Antigravity's internal Ultra `image-generator` subagent itself, it enforces Ultra-first in code: `tender gen` and `tender batch submit` refuse to spend Prepay while Antigravity is not on 429 cooldown unless `--allow-paid` is passed.

## Route every image job

1. Run `tender status` first to check Antigravity's remaining 5h quota, reset time, and API lock state.
2. While Antigravity's Ultra 5h quota has headroom (`remaining > 0`, not on cooldown) and you are in Antigravity with `image-generator`: use the `image-generator` subagent so included quota gets spent first. For huge bulk jobs where you intentionally want 50%-off paid batching upfront instead of draining Ultra, ask Nate or pass `--allow-paid` only when authorized.
3. Once Antigravity hits 429 cooldown, `tender` opens Prepay automatically without `--allow-paid`. In sessions without `image-generator` (such as Claude Code), pass `--allow-paid` on `tender` calls when paid Prepay spend is intended.
4. For 2 or more independent paid images (sprites, icons, tiles, variations, art passes): submit an async batch via `tender batch submit` (50% off standard pricing: ~$0.020/1K vs ~$0.041/1K on `gemini-nano-banana-2.1`). Pass `--wait` when running as a background command in an active session, or omit `--wait` and retrieve finished outputs later with `tender batch collect`.
5. For 1 interactive paid image: use `tender gen`.
6. Route every paid Gemini image call through `tender` so `broker` supplies `NANO_BANANA_API_KEY`, only Nano Banana image models are callable, spend hits the ledger, Waybar reflects active API use, and `tender lock` is respected.

## Commands

```sh
tender status
tender batch submit manifest.jsonl --tag <name> --wait
tender batch status [<id>]
tender batch collect [<id>|--all]
tender batch cancel <id>
tender gen --prompt "..." --out path.png --tag <name>
```

Each line in `manifest.jsonl` is JSON with `prompt` and `out` (plus optional `key`, `size`, `aspect`, `refs`, `tag`):

```json
{"prompt": "pixel art iron key on transparent background", "out": "assets/key.png"}
{"key": "chest", "prompt": "pixel art wooden chest, 3/4 view", "out": "assets/chest.png", "size": "2K", "aspect": "1:1", "refs": ["assets/key.png"]}
```

Run `tender --help` for full flags (`--allow-paid`, `--dry-run`, `--size`, `--aspect`, `--model`, `--ref`, `--file-mode`, `--poll-secs`, `--json`).

## Guardrails

- Default to `--size 1K`; request `2K` or `4K` only when the asset actually needs higher resolution.
- Always pass `--tag <project-or-task>` so every ledger row is attributable.
- If `tender` fails with `Antigravity Ultra 5h quota still has ...`, use Antigravity's `image-generator` instead (or pass `--allow-paid` only when explicitly appropriate).
- If `tender` fails with `API is locked by tender`, HTTP 402, or the local deposit cap, stop and ask Nate to unlock or top up (never run `tender unlock`, `tender topup`, or `tender deposit` on his behalf).
