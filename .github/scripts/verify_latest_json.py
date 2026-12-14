"""초안 릴리스의 latest.json 이 기존 사용자 업데이트를 깨뜨리지 않는지 공개 전에 확인한다.

- version 이 태그와 같다
- Windows·macOS(arm64·x64) 항목이 모두 있다
- 모든 다운로드 URL 이 이 태그의 실제 자산을 가리킨다
- 모든 서명이 해당 .sig 자산과 같고, 앱에 내장된 업데이터 공개키로 실제 검증된다
  (공개키가 다르면 기존 앱이 업데이트를 거부한다)

환경 변수: GITHUB_REPOSITORY, RELEASE_ID, TAG, GH_TOKEN. gh CLI 와 cryptography 패키지를 쓴다.
"""
import base64
import hashlib
import json
import os
import subprocess
import sys

REQUIRED_PLATFORMS = ("windows-x86_64", "darwin-aarch64", "darwin-x86_64")

errors = []


def fail(msg):
    errors.append(msg)
    print(f"::error::{msg}")


def gh_api(path, accept=None):
    cmd = ["gh", "api", path]
    if accept:
        cmd += ["-H", f"Accept: {accept}"]
    return subprocess.run(cmd, check=True, capture_output=True).stdout


def minisign_verify(pubkey_b64, sig_b64, data):
    """Tauri 업데이터와 같은 방식(minisign)으로 서명을 검증한다."""
    from cryptography.exceptions import InvalidSignature
    from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PublicKey

    pk_lines = base64.b64decode(pubkey_b64).decode().strip().splitlines()
    pk = base64.b64decode(pk_lines[-1])
    pk_keyid, pk_raw = pk[2:10], pk[10:42]

    sig_lines = base64.b64decode(sig_b64).decode().strip().splitlines()
    sig = base64.b64decode(sig_lines[1])
    alg, keyid, sig_raw = sig[:2], sig[2:10], sig[10:74]
    trusted = sig_lines[2].split("trusted comment: ", 1)[1].encode()
    global_sig = base64.b64decode(sig_lines[3])

    if keyid != pk_keyid:
        return "서명 키 ID 가 앱 공개키와 다릅니다"
    key = Ed25519PublicKey.from_public_bytes(pk_raw)
    msg = hashlib.blake2b(data, digest_size=64).digest() if alg == b"ED" else data
    try:
        key.verify(sig_raw, msg)
        key.verify(global_sig, sig_raw + trusted)
    except InvalidSignature:
        return "서명이 파일 내용과 맞지 않습니다"
    return None


def main():
    repo = os.environ["GITHUB_REPOSITORY"]
    release_id = os.environ["RELEASE_ID"]
    tag = os.environ["TAG"]

    conf_path = os.path.join(os.path.dirname(__file__), "..", "..", "src-tauri", "tauri.conf.json")
    with open(conf_path, encoding="utf-8") as f:
        pubkey = json.load(f)["plugins"]["updater"]["pubkey"]

    assets = json.loads(gh_api(f"repos/{repo}/releases/{release_id}/assets?per_page=100"))
    by_name = {a["name"]: a for a in assets}
    print("자산:", ", ".join(sorted(by_name)))

    def download(name):
        return gh_api(f"repos/{repo}/releases/assets/{by_name[name]['id']}", "application/octet-stream")

    if "latest.json" not in by_name:
        fail("latest.json 이 없습니다")
        return
    latest = json.loads(download("latest.json"))

    want_version = tag[1:] if tag.startswith("v") else tag
    if latest.get("version") != want_version:
        fail(f"version {latest.get('version')!r} != {want_version!r}")

    platforms = latest.get("platforms") or {}
    for p in REQUIRED_PLATFORMS:
        if p not in platforms:
            fail(f"{p} 항목이 없습니다 — 해당 사용자는 업데이트를 받지 못합니다")

    prefix = f"https://github.com/{repo}/releases/download/{tag}/"
    checked = {}
    for plat, entry in sorted(platforms.items()):
        url = entry.get("url", "")
        sig = (entry.get("signature") or "").strip()
        if not url.startswith(prefix):
            fail(f"{plat}: URL 이 이 태그를 가리키지 않습니다: {url}")
            continue
        name = url[len(prefix):]
        if name not in by_name:
            fail(f"{plat}: URL 의 자산 {name} 이 릴리스에 없습니다")
            continue
        if name + ".sig" not in by_name:
            fail(f"{plat}: {name}.sig 가 없습니다")
            continue
        if not sig:
            fail(f"{plat}: 서명이 비어 있습니다")
            continue
        if download(name + ".sig").decode().strip() != sig:
            fail(f"{plat}: latest.json 의 서명이 {name}.sig 와 다릅니다")
            continue
        if name not in checked:
            checked[name] = minisign_verify(pubkey, sig, download(name))
        if checked[name]:
            fail(f"{plat}: {name} — {checked[name]}")
        else:
            print(f"✓ {plat}: {name}")


if __name__ == "__main__":
    main()
    if errors:
        print(f"{len(errors)}건 실패 — 초안을 공개하지 않습니다.")
        sys.exit(1)
    print("latest.json 무결성 확인 완료")
