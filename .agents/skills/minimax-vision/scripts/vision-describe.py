#!/usr/bin/env python3
"""Describe an image with MiniMax vision via the official mmx-cli.

Reads the MiniMax API key from opencode's auth store at call time and prints
the model's (markdown) description to stdout.
"""
import json
import os
import shutil
import subprocess
import sys


def load_api_key() -> str:
    auth_file = os.environ.get(
        "OPENCODE_AUTH_FILE",
        os.path.expanduser("~/.local/share/opencode/auth.json"),
    )
    if not os.path.isfile(auth_file):
        print(f"minimax-vision: opencode auth file not found at {auth_file}", file=sys.stderr)
        sys.exit(1)
    try:
        with open(auth_file, encoding="utf-8") as f:
            key = json.load(f)["minimax"]["key"]
    except (OSError, KeyError, json.JSONDecodeError) as e:
        print(
            f"minimax-vision: could not read minimax key from {auth_file} "
            f"(run: opencode auth login): {e}",
            file=sys.stderr,
        )
        sys.exit(1)
    if not key:
        print(
            f"minimax-vision: no minimax key in {auth_file} (run: opencode auth login)",
            file=sys.stderr,
        )
        sys.exit(1)
    return key


def describe(image: str, prompt: str | None, key: str, *extra: str) -> subprocess.CompletedProcess[str]:
    npx = shutil.which("npx")
    if npx is None:
        print("minimax-vision: npx not found on PATH", file=sys.stderr)
        sys.exit(1)
    cmd = [npx, "-y", "mmx-cli", "vision", "describe", "--api-key", key, "--image", image]
    if prompt:
        cmd += ["--prompt", prompt]
    cmd += ["--output", "json", *extra]
    return subprocess.run(cmd, capture_output=True, text=True)


def main() -> int:
    if len(sys.argv) < 2:
        print(f"usage: {os.path.basename(sys.argv[0])} <image> [prompt]", file=sys.stderr)
        return 2

    image = sys.argv[1]
    prompt = sys.argv[2] if len(sys.argv) > 2 else None
    key = load_api_key()

    proc = describe(image, prompt, key)

    if proc.returncode != 0 or "401" in proc.stdout + proc.stderr:
        for region in ("global", "cn"):
            retry = describe(image, prompt, key, "--region", region)
            if retry.returncode == 0:
                proc = retry
                break
        else:
            print(proc.stderr or proc.stdout, file=sys.stderr)
            return proc.returncode

    out = proc.stdout.strip()
    if not out:
        print(proc.stderr or "minimax-vision: empty response", file=sys.stderr)
        return 1

    try:
        payload = json.loads(out)
    except json.JSONDecodeError:
        print(out)
        return 0

    base_resp = payload.get("base_resp", {}) if isinstance(payload, dict) else {}
    if base_resp.get("status_code") not in (None, 0):
        print(
            f"minimax-vision: API error: {base_resp.get('status_msg', 'unknown')}",
            file=sys.stderr,
        )
        return 1

    content = payload.get("content") if isinstance(payload, dict) else None
    if isinstance(content, str):
        print(content)
    else:
        print(json.dumps(payload, ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
