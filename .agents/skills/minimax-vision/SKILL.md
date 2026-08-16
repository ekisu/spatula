---
name: minimax-vision
description: Use when the user wants image understanding — describing, reading text in, or answering questions about an image (local file or URL) with MiniMax vision. Runs the official mmx-cli via npx; the API key is pulled from opencode's auth store at call time. Not for generating images/video/music/speech (those are generation tools, not vision).
---

# MiniMax Vision (image understanding)

Describe or answer questions about an image using MiniMax's official CLI (`mmx-cli`),
run through `npx`. The MiniMax API key is read from opencode's auth store
(`~/.local/share/opencode/auth.json`, `minimax` entry) at call time, so there is
no persisted credential and no separate login step.

## Command

Run the bundled helper from the repo root:

```bash
.agents/skills/minimax-vision/scripts/vision-describe.py <image> [prompt]
```

- `<image>`: path to a local image file, or an `http(s)://` URL.
- `[prompt]`: optional instruction, e.g. `"What text appears in this screenshot?"`.
  Omit it for a general description of the image (the CLI defaults to
  "Describe the image.").

The helper maps `<image>` to `--image` and `[prompt]` to `--prompt`, invokes
`npx -y mmx-cli vision describe --api-key <key> --image <image> [--prompt <prompt>] --output json`,
parses the JSON response, and prints the decoded `content` (markdown with real
line breaks) to stdout. Region is auto-detected by the CLI; if a call returns
401, the helper retries with `--region global`, then `--region cn`.

## Examples

- Describe a local screenshot: `.agents/skills/minimax-vision/scripts/vision-describe.py assets/enchanted-wilds.jpg`
- Ask about a URL: `.agents/skills/minimax-vision/scripts/vision-describe.py https://example.com/img.jpg "Read the text in the banner"`
- Debug a UI render: `.agents/skills/minimax-vision/scripts/vision-describe.py screenshot.png "What widgets are visible and are any overlapping?"`

## Notes

- Consumes Token Plan vision quota.
- The image must be readable locally or publicly fetchable; MiniMax fetches URLs server-side.
- Prefer the describe output verbatim when reporting back to the user.
