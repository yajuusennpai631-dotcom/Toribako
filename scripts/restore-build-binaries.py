#!/usr/bin/env python3
"""ビルドに必要なバイナリ（アイコンPNGとgradle-wrapper.jar）を復元する。

初回アップロード経路がUTF-8テキストしか運べなかったため、これら21件は
assets/build-binaries.json にbase64で置いてある。署名鍵などの秘密情報は
含まれていない。書き込み先は許可リスト内の相対パスだけに限り、
SHA-256が合わないものは書かない。

使い方: python3 scripts/restore-build-binaries.py [--check]
  --check  書かずに、既存ファイルとパックの一致だけ確認する
"""

import base64
import hashlib
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PACK = ROOT / "assets" / "build-binaries.json"

ALLOWED_PREFIXES = (
    "crates/app/icons/",
    "crates/app/gen/android/app/src/main/res/mipmap-",
)
ALLOWED_FILES = {"crates/app/gen/android/gradle/wrapper/gradle-wrapper.jar"}


def allowed(path: str) -> bool:
    if path in ALLOWED_FILES:
        return True
    return path.startswith(ALLOWED_PREFIXES) and path.endswith(".png")


def main() -> int:
    check_only = "--check" in sys.argv[1:]
    pack = json.loads(PACK.read_text(encoding="utf-8"))
    restored = 0
    for entry in pack["files"]:
        rel = entry["path"]
        if not allowed(rel) or ".." in Path(rel).parts:
            print(f"許可されていないパスです: {rel}", file=sys.stderr)
            return 1
        data = base64.b64decode(entry["base64"], validate=True)
        digest = hashlib.sha256(data).hexdigest()
        if digest != entry["sha256"] or len(data) != entry["size"]:
            print(f"チェックサムが合いません: {rel}", file=sys.stderr)
            return 1
        dest = ROOT / rel
        if dest.exists() and hashlib.sha256(dest.read_bytes()).hexdigest() == digest:
            continue
        if check_only:
            print(f"未復元または不一致: {rel}", file=sys.stderr)
            return 1
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest.write_bytes(data)
        restored += 1
    print(f"build binaries OK ({len(pack['files'])} files, restored {restored})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
