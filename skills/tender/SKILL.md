---
name: tender
description: Generate images with Nano Banana and check Antigravity 5h image quota, Gemini API Prepay spend, or the monthly credits of ElevenLabs, Suno and Meshy (balance and reset day) through the tender CLI. Use whenever generating game art, sprites, icons, tiles, or illustrations, hitting a 429 image quota reset, batching multiple images, checking Nano Banana quota and API spend, or checking or recording ElevenLabs, Suno or Meshy credits.
---

# tender

`tender` monitors Antigravity's 5h Ultra image quota and dispenses paid Gemini API Prepay image generation via `broker` (`NANO_BANANA_API_KEY`), keeping spend logged and capped to Nano Banana image models only.

Because `tender` cannot invoke Antigravity's internal Ultra `image-generator` subagent itself, it enforces Ultra-first in code: `tender gen` and `tender batch submit` refuse to spend Prepay while Antigravity is not on 429 cooldown unless `--allow-paid` is passed.

## Route every image job

1. Run `tender status` first to check Antigravity's remaining 5h quota, reset time, and API lock state.
2. While Antigravity's Ultra 5h quota has headroom (`remaining > 0`, not on cooldown) and you are in Antigravity with `image-generator`: use the `image-generator` subagent so included quota gets spent first. For huge bulk jobs where you intentionally want 50%-off paid batching upfront instead of draining Ultra, ask Nate or pass `--allow-paid` only when authorized.
3. Once Antigravity hits 429 cooldown, or its estimated quota reaches 0, `tender` opens Prepay automatically without `--allow-paid`. In sessions without `image-generator` (such as Claude Code), pass `--allow-paid` on `tender` calls when paid Prepay spend is intended.
4. For 2 or more independent paid images (sprites, icons, tiles, variations, art passes): submit an async batch via `tender batch submit` (50% off standard pricing: ~$0.020/1K vs ~$0.041/1K on `gemini-nano-banana-2.1`). Pass `--wait` when running as a background command in an active session, or omit `--wait` and retrieve finished outputs later with `tender batch collect`.
5. For 1 interactive paid image: use `tender gen`.
6. Route every paid Gemini image call through `tender` so `broker` supplies `NANO_BANANA_API_KEY`, only Nano Banana image models are callable, spend hits the ledger, Waybar reflects active API use, and `tender lock` is respected.

## Commands

```sh
tender status
tender batch submit manifest.jsonl --tag <name> --wait
tender batch status [<id>]
tender batch collect [<id>|--all]
tender batch cancel <id>...
tender batch recover
tender gen --prompt "..." --out path.png --tag <name>
```

Each line in `manifest.jsonl` is JSON with `prompt` and `out` (plus optional `key`, `size`, `aspect`, `refs`, `tag`):

```json
{"prompt": "pixel art iron key on transparent background", "out": "assets/key.png"}
{"key": "chest", "prompt": "pixel art wooden chest, 3/4 view", "out": "assets/chest.png", "size": "2K", "aspect": "1:1", "refs": ["assets/key.png"]}
```

Each output needs its own path ending in .png, .webp or .jpg, and an existing file is an error unless `--overwrite` is passed. Unknown manifest fields are errors too (the list of reference images is `refs`). `--dry-run` prices a job and runs every check for free. `tender --help` lists the rest.

## Exit codes

| Code | Meaning | Do |
|---|---|---|
| 0 | done | |
| 1 | failed, nothing bought | fix the cause, then retry |
| 2 | bad arguments | fix the command |
| 3 | bought, but an image was refused or not saved | read stderr: use the kept file, change the prompt, or fix the path and `tender batch collect <id>` again. Collecting again never bills twice |
| 4 | outcome unknown, may have been bought | for a batch run `tender batch recover`; for `gen` tell Nate before spending again |
| 5 | refused by tender | see Guardrails |
| 6 | rate limited | wait, then retry |

## Guardrails

- Default to `--size 1K`; request `2K` or `4K` only when the asset actually needs higher resolution.
- Always pass `--tag <project-or-task>` so every ledger row is attributable.
- If `tender` fails with `Antigravity Ultra 5h quota still has ...`, use Antigravity's `image-generator` instead (or pass `--allow-paid` only when explicitly appropriate).
- Unlocking, top-ups, deposits, `tender ledger --repair` and `tender batch discard --force` are Nate's to run. If `tender` fails with `API is locked by tender`, HTTP 402, the local deposit cap, or unreadable records, stop and ask.

## Monthly credits (ElevenLabs, Suno, Meshy)

`tender credits` shows each service's balance, when it refills and how it is spending. Keep it current when you touch one of these services, so Nate's lamp is right:

- **Suno:** after `account-usage`, record it: `tender credits set suno --left <credits_remaining> --limit <monthly_limit> --dl-left <download_credits_remaining> --dl-limit 60 --plan "<plan name>"`. After a generation or download you did not re-check, `tender credits spend suno 10 --what "2 takes, v6-wild" --tag <project>` (`--downloads 1` for a download, with `0` credits).
- **ElevenLabs and Meshy:** after spending, run `tender credits read elevenlabs` (or `meshy`) in the same hour; the broker grant you just used is still live, so it asks nothing. Without a fresh grant, `tender credits spend <name> <credits> --what ... --tag ...` instead.
- Never edit `[credits.*]` in Nate's config to match what you saw. When tender prints a suggestion (`set reset_day = 11`), pass it on to Nate.

