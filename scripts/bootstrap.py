#!/usr/bin/env python3
"""ติดตั้ง rush-search เป็น MCP กลางของ OpenCode แบบกดครั้งเดียว"""

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
IS_WINDOWS = os.name == "nt"
BINARY_PATH = REPO_ROOT / "target" / "release" / ("rush-search.exe" if IS_WINDOWS else "rush-search")
CACHE_DIR = REPO_ROOT / ".rush-cache"
DOWNLOAD_DIR = REPO_ROOT / "downloads"
KEYSTORE_PATH = CACHE_DIR / "keystore.json"
CONFIG_PATH = Path.home() / ".config" / "opencode" / "opencode.jsonc"
BACKUP_PATH = Path(str(CONFIG_PATH) + ".bak-bootstrap")
DESIRED_FIELDS = {
    "cwd": str(REPO_ROOT),
    "pool": True,
    "protocol": "legacy",
}
MCP_ENV = {
    "RUSH_SEARCH_CACHE_DIR": str(CACHE_DIR),
    "RUSH_SEARCH_DOWNLOAD_DIR": str(DOWNLOAD_DIR),
    "RUSH_SEARCH_DOC_SANDBOX_DIR": str(DOWNLOAD_DIR),
    "RUSH_SEARCH_KEYSTORE_PATH": str(KEYSTORE_PATH),
    "RUSH_SEARCH_LOG_LEVEL": "warn",
}

OPENCODE_MISSING_MESSAGE = """ไม่พบ OpenCode CLI (คำสั่ง `opencode`) ใน PATH
กรุณาติดตั้ง OpenCode ก่อน แล้วเปิดเทอร์มินัลใหม่และรันตัวติดตั้งนี้อีกครั้ง:
  - เอกสารและวิธีติดตั้ง: https://opencode.ai/docs/
  - Windows (ต้องมี Node.js ก่อน): npm install -g opencode-ai
  - macOS/Linux: curl -fsSL https://opencode.ai/install | bash
ตรวจสอบหลังติดตั้งด้วยคำสั่ง: opencode --version"""

CARGO_MISSING_MESSAGE = """ไม่พบ Rust toolchain (คำสั่ง `cargo` หรือ `scripts\\cargo.cmd`) สำหรับ build ครั้งแรก
กรุณาติดตั้ง Rust ก่อน แล้วเปิดเทอร์มินัลใหม่และรันตัวติดตั้งนี้อีกครั้ง:
  - ดาวน์โหลดตัวติดตั้งจาก: https://rustup.rs
  - Windows: รัน rustup-init.exe จากเว็บดังกล่าว แล้วตรวจสอบด้วยคำสั่ง: cargo --version
  - macOS/Linux: curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh"""


def configure_output():
    for stream in (sys.stdout, sys.stderr):
        try:
            stream.reconfigure(encoding="utf-8", errors="replace")
        except (AttributeError, ValueError):
            pass


def command_prefix_for_path(path_value):
    if IS_WINDOWS:
        lowered = path_value.lower()
        if lowered.endswith(".cmd") or lowered.endswith(".bat"):
            return ["cmd", "/c", path_value]
        if lowered.endswith(".ps1"):
            return ["powershell", "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", path_value]
    return [path_value]


def resolve_opencode():
    found = shutil.which("opencode")
    if not found:
        return None
    return command_prefix_for_path(found)


def resolve_cargo():
    if IS_WINDOWS:
        wrapper = REPO_ROOT / "scripts" / "cargo.cmd"
        if wrapper.is_file():
            return ["cmd", "/c", str(wrapper)]
    found = shutil.which("cargo")
    if not found:
        return None
    return command_prefix_for_path(found)


def run_capture(command, timeout=120, cwd=None):
    return subprocess.run(
        command,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=timeout,
        cwd=cwd,
    )


def run_inherit(command, cwd=None):
    return subprocess.run(command, cwd=cwd)


def mcp_registered(opencode_prefix):
    last_output = ""
    last_registered = False
    for attempt in range(2):
        result = run_capture(opencode_prefix + ["mcp", "list"], timeout=60)
        output = (result.stdout or "") + (result.stderr or "")
        if result.returncode != 0:
            last_registered = None
            last_output = output.strip()
        else:
            found_line = None
            for line in (result.stdout or "").splitlines():
                if re.search(r"\brush-search\b", line):
                    found_line = line.strip()
                    break
            if found_line is not None:
                return True, found_line
            last_registered = False
            last_output = output.strip()
        if attempt == 0:
            time.sleep(1)
    return last_registered, last_output


def skip_string(text, start):
    index = start + 1
    while index < len(text):
        char = text[index]
        if char == "\\":
            index += 2
            continue
        if char == '"':
            return index + 1
        index += 1
    return len(text)


def skip_comment(text, start):
    if text.startswith("//", start):
        end = text.find("\n", start)
        return len(text) if end == -1 else end
    if text.startswith("/*", start):
        end = text.find("*/", start + 2)
        return len(text) if end == -1 else end + 2
    return start


def skip_whitespace_and_comments(text, start, limit=None):
    if limit is None:
        limit = len(text)
    index = start
    while index < limit:
        if text[index] in " \t\r\n":
            index += 1
        elif text.startswith("//", index) or text.startswith("/*", index):
            index = skip_comment(text, index)
        else:
            break
    return index


def decode_string(text, start):
    end = skip_string(text, start)
    raw = text[start:end]
    try:
        decoded = json.loads(raw)
    except (ValueError, json.JSONDecodeError):
        decoded = raw[1:-1] if len(raw) >= 2 else raw
    return decoded, end


def find_matching_brace(text, open_index):
    depth = 0
    index = open_index
    while index < len(text):
        char = text[index]
        if char == '"':
            index = skip_string(text, index)
            continue
        if text.startswith("//", index) or text.startswith("/*", index):
            index = skip_comment(text, index)
            continue
        if char == "{":
            depth += 1
        elif char == "}":
            depth -= 1
            if depth == 0:
                return index
        index += 1
    return None


def find_value_end(text, start, object_close):
    depth = 0
    index = start
    while index < object_close:
        char = text[index]
        if char == '"':
            index = skip_string(text, index)
            continue
        if text.startswith("//", index) or text.startswith("/*", index):
            index = skip_comment(text, index)
            continue
        if char in "{[":
            depth += 1
        elif char in "}]":
            if depth == 0:
                break
            depth -= 1
        elif char == "," and depth == 0:
            break
        index += 1
    end = index
    while end > start and text[end - 1] in " \t\r\n":
        end -= 1
    return end


def find_top_level_key(text, object_open, object_close, key):
    depth = 0
    index = object_open + 1
    while index < object_close:
        char = text[index]
        if char == '"':
            decoded, next_index = decode_string(text, index)
            if depth == 0:
                colon = skip_whitespace_and_comments(text, next_index, object_close)
                if colon < object_close and text[colon] == ":":
                    if decoded == key:
                        value_start = skip_whitespace_and_comments(text, colon + 1, object_close)
                        value_end = find_value_end(text, value_start, object_close)
                        return index, value_start, value_end
            index = next_index
            continue
        if text.startswith("//", index) or text.startswith("/*", index):
            index = skip_comment(text, index)
            continue
        if char in "{[":
            depth += 1
        elif char in "}]":
            if depth > 0:
                depth -= 1
        index += 1
    return None


def find_key_with_object_value(text, key):
    index = 0
    while index < len(text):
        char = text[index]
        if char == '"':
            decoded, next_index = decode_string(text, index)
            colon = skip_whitespace_and_comments(text, next_index)
            if colon < len(text) and text[colon] == ":":
                value_start = skip_whitespace_and_comments(text, colon + 1)
                if value_start < len(text) and text[value_start] == "{":
                    close_index = find_matching_brace(text, value_start)
                    if close_index is not None and decoded == key:
                        return index, value_start, close_index
            index = next_index
            continue
        if text.startswith("//", index) or text.startswith("/*", index):
            index = skip_comment(text, index)
            continue
        index += 1
    return None


def find_root_object(text):
    index = 0
    while index < len(text):
        char = text[index]
        if char == '"':
            index = skip_string(text, index)
            continue
        if text.startswith("//", index) or text.startswith("/*", index):
            index = skip_comment(text, index)
            continue
        if char == "{":
            close_index = find_matching_brace(text, index)
            if close_index is None:
                return None
            return index, close_index
        index += 1
    return None


def line_indent(text, index):
    line_start = text.rfind("\n", 0, index) + 1
    end = line_start
    while end < index and text[end] in " \t":
        end += 1
    return text[line_start:end]


def indent_unit_for(indent):
    return "\t" if "\t" in indent else "  "


def json_literal(value):
    return json.dumps(value, ensure_ascii=False)


def value_matches(raw_value, desired):
    stripped = raw_value.strip()
    if stripped == json_literal(desired):
        return True
    try:
        return json.loads(stripped) == desired
    except (ValueError, json.JSONDecodeError):
        return False


def get_rush_status(text):
    located = find_key_with_object_value(text, "rush-search")
    if located is None:
        return {
            "block_exists": False,
            "fields": {name: {"ok": False, "current": None, "exists": False} for name in DESIRED_FIELDS},
        }
    _key_start, object_open, object_close = located
    fields = {}
    for name, desired in DESIRED_FIELDS.items():
        found = find_top_level_key(text, object_open, object_close, name)
        if found is None:
            fields[name] = {"ok": False, "current": None, "exists": False}
        else:
            _found_key, value_start, value_end = found
            raw_value = text[value_start:value_end]
            fields[name] = {
                "ok": value_matches(raw_value, desired),
                "current": raw_value.strip(),
                "exists": True,
            }
    return {"block_exists": True, "fields": fields}


def replace_object_inner(text, object_open, object_close, field_parent_indent, new_field_lines):
    inner = text[object_open + 1:object_close]
    body = inner.strip()
    if body.endswith(","):
        body = body[:-1].rstrip()
    unit = indent_unit_for(field_parent_indent)
    field_indent = field_parent_indent + unit
    items = []
    if body:
        items.append(body)
    items.extend(new_field_lines)
    new_inner = "\n" + field_indent + (",\n" + field_indent).join(items) + "\n" + field_parent_indent
    return text[:object_open + 1] + new_inner + text[object_close:]


def make_rush_block_lines(base_indent):
    unit = indent_unit_for(base_indent)
    inner = base_indent + unit
    inner_deep = inner + unit
    environment_lines = []
    env_items = list(MCP_ENV.items())
    for position, (name, value) in enumerate(env_items):
        comma = "," if position < len(env_items) - 1 else ""
        environment_lines.append(f"{inner_deep}{json.dumps(name)}: {json_literal(value)}{comma}")
    lines = [
        '"rush-search": {',
        f'{inner}"type": "local",',
        f'{inner}"command": [{json_literal(str(BINARY_PATH))}],',
        f'{inner}"environment": {{',
        *environment_lines,
        f"{inner}}},",
        f'{inner}"cwd": {json_literal(DESIRED_FIELDS["cwd"])},',
        f'{inner}"pool": true,',
        f'{inner}"protocol": "legacy"',
        f"{base_indent}}}",
    ]
    return "\n".join(lines)


def make_servers_block_lines(base_indent):
    unit = indent_unit_for(base_indent)
    child_indent = base_indent + unit
    return (
        '"servers": {\n'
        + child_indent
        + make_rush_block_lines(child_indent)
        + "\n"
        + base_indent
        + "}"
    )


def make_mcp_block_lines(base_indent):
    unit = indent_unit_for(base_indent)
    child_indent = base_indent + unit
    return (
        '"mcp": {\n'
        + child_indent
        + make_servers_block_lines(child_indent)
        + "\n"
        + base_indent
        + "}"
    )


def build_fresh_config():
    return "{\n  " + make_mcp_block_lines("  ") + "\n}\n"


def create_missing_rush_block(text):
    if not text.strip():
        return build_fresh_config()
    root = find_root_object(text)
    if root is None:
        raise ValueError("ไฟล์คอนฟิกไม่มีออบเจกต์หลักที่ถูกต้อง กรุณาตรวจสอบไฟล์แล้วรันใหม่อีกครั้ง")
    root_open, root_close = root
    mcp_found = find_top_level_key(text, root_open, root_close, "mcp")
    if mcp_found is not None:
        mcp_key_start, mcp_open, _mcp_end = mcp_found
        if mcp_open >= len(text) or text[mcp_open] != "{":
            raise ValueError("บล็อก mcp ในไฟล์คอนฟิกไม่ใช่กลุ่มที่ถูกต้อง กรุณาตรวจสอบไฟล์แล้วรันใหม่อีกครั้ง")
        mcp_close = find_matching_brace(text, mcp_open)
        if mcp_close is None:
            raise ValueError("ไฟล์คอนฟิกมีปีกกาเปิดปิดไม่ตรงกัน กรุณาตรวจสอบไฟล์แล้วรันใหม่อีกครั้ง")
        mcp_indent = line_indent(text, mcp_key_start)
        servers_found = find_top_level_key(text, mcp_open, mcp_close, "servers")
        if servers_found is not None:
            servers_key_start, servers_open, _servers_end = servers_found
            if servers_open >= len(text) or text[servers_open] != "{":
                raise ValueError("บล็อก mcp.servers ในไฟล์คอนฟิกไม่ใช่กลุ่มที่ถูกต้อง กรุณาตรวจสอบไฟล์แล้วรันใหม่อีกครั้ง")
            servers_close = find_matching_brace(text, servers_open)
            if servers_close is None:
                raise ValueError("ไฟล์คอนฟิกมีปีกกาเปิดปิดไม่ตรงกัน กรุณาตรวจสอบไฟล์แล้วรันใหม่อีกครั้ง")
            servers_indent = line_indent(text, servers_key_start)
            unit = indent_unit_for(servers_indent)
            rush_indent = servers_indent + unit
            return replace_object_inner(
                text,
                servers_open,
                servers_close,
                servers_indent,
                [make_rush_block_lines(rush_indent)],
            )
        unit = indent_unit_for(mcp_indent)
        servers_indent = mcp_indent + unit
        return replace_object_inner(
            text,
            mcp_open,
            mcp_close,
            mcp_indent,
            [make_servers_block_lines(servers_indent)],
        )
    return replace_object_inner(text, root_open, root_close, "", [make_mcp_block_lines("  ")])


def patch_config_text(text):
    changed = False
    located = find_key_with_object_value(text, "rush-search")
    if located is None:
        return create_missing_rush_block(text), True
    _key_start, object_open, _object_close = located
    for name, desired in DESIRED_FIELDS.items():
        current_located = find_key_with_object_value(text, "rush-search")
        if current_located is None:
            raise ValueError("ไม่พบบล็อก rush-search ในไฟล์คอนฟิก กรุณาตรวจสอบไฟล์แล้วรันใหม่อีกครั้ง")
        _current_key, current_open, current_close = current_located
        found = find_top_level_key(text, current_open, current_close, name)
        if found is None:
            continue
        _found_key, value_start, value_end = found
        if not value_matches(text[value_start:value_end], desired):
            text = text[:value_start] + json_literal(desired) + text[value_end:]
            changed = True
    located = find_key_with_object_value(text, "rush-search")
    if located is None:
        raise ValueError("ไม่พบบล็อก rush-search ในไฟล์คอนฟิก กรุณาตรวจสอบไฟล์แล้วรันใหม่อีกครั้ง")
    key_start, object_open, object_close = located
    missing = []
    for name, desired in DESIRED_FIELDS.items():
        if find_top_level_key(text, object_open, object_close, name) is None:
            missing.append(f"{json.dumps(name)}: {json_literal(desired)}")
    if missing:
        text = replace_object_inner(text, object_open, object_close, line_indent(text, key_start), missing)
        changed = True
    return text, changed


def ensure_backup():
    if CONFIG_PATH.is_file() and not BACKUP_PATH.exists():
        shutil.copyfile(CONFIG_PATH, BACKUP_PATH)
        return True
    return False


def patch_config_file():
    if not CONFIG_PATH.is_file():
        CONFIG_PATH.parent.mkdir(parents=True, exist_ok=True)
        CONFIG_PATH.write_text(build_fresh_config(), encoding="utf-8")
        return True
    original_text = CONFIG_PATH.read_bytes().decode("utf-8")
    ensure_backup()
    new_text, changed = patch_config_text(original_text)
    if changed:
        CONFIG_PATH.write_bytes(new_text.encode("utf-8"))
    return changed


def print_field_status(status):
    field_labels = {
        "cwd": "cwd (โฟลเดอร์ทำงานของเซิร์ฟเวอร์)",
        "pool": "pool (ใช้เซิร์ฟเวอร์ร่วม)",
        "protocol": "protocol (โหมดการเชื่อมต่อ)",
    }
    for name, desired in DESIRED_FIELDS.items():
        info = status["fields"].get(name, {"ok": False, "current": None, "exists": False})
        label = field_labels[name]
        if info["ok"]:
            print(f"  - {label}: ถูกต้องแล้ว ({info['current']})")
        elif not info["exists"]:
            print(f"  - {label}: ยังไม่มี (ค่าที่ต้องการ: {json_literal(desired)})")
        else:
            print(f"  - {label}: ไม่ถูกต้อง (ปัจจุบัน: {info['current']}, ค่าที่ต้องการ: {json_literal(desired)})")


def do_check():
    print("=== ตรวจสถานะการติดตั้ง rush-search (โหมด --check ไม่มีการแก้ไขไฟล์ใด ๆ) ===")
    overall_ok = True

    binary_exists = BINARY_PATH.is_file()
    if binary_exists:
        print(f"ไฟล์ปฏิบัติการ (binary): มีอยู่ - {BINARY_PATH}")
    else:
        print(f"ไฟล์ปฏิบัติการ (binary): ไม่พบ - รอการ build ที่ {BINARY_PATH}")
        overall_ok = False

    cache_exists = CACHE_DIR.is_dir()
    download_exists = DOWNLOAD_DIR.is_dir()
    print(f"โฟลเดอร์แคช (.rush-cache): {'มีอยู่' if cache_exists else 'ไม่พบ'} - {CACHE_DIR}")
    print(f"โฟลเดอร์ดาวน์โหลด (downloads): {'มีอยู่' if download_exists else 'ไม่พบ'} - {DOWNLOAD_DIR}")
    if not cache_exists or not download_exists:
        overall_ok = False

    cargo_prefix = resolve_cargo()
    if cargo_prefix is not None:
        print("Rust toolchain สำหรับ build: พร้อมใช้งาน (scripts\\cargo.cmd บน Windows หรือ cargo ใน PATH)")
    else:
        print("Rust toolchain สำหรับ build: ไม่พบ (จำเป็นเฉพาะเมื่อยังไม่มีไฟล์ปฏิบัติการ)")
        if not binary_exists:
            overall_ok = False

    opencode_prefix = resolve_opencode()
    if opencode_prefix is None:
        print("OpenCode CLI: ไม่พบใน PATH")
        print(OPENCODE_MISSING_MESSAGE)
        overall_ok = False
    else:
        print("OpenCode CLI: พบใน PATH")
        try:
            registered, detail = mcp_registered(opencode_prefix)
        except (FileNotFoundError, subprocess.TimeoutExpired, OSError) as error:
            registered, detail = None, str(error)
        if registered is True:
            print(f"การลงทะเบียน MCP กลาง (rush-search): ลงทะเบียนแล้ว ({detail})")
        elif registered is False:
            print("การลงทะเบียน MCP กลาง (rush-search): ยังไม่ได้ลงทะเบียน")
            overall_ok = False
        else:
            print(f"การลงทะเบียน MCP กลาง (rush-search): ตรวจสอบไม่ได้ ({detail})")
            overall_ok = False

    if not CONFIG_PATH.is_file():
        print(f"ไฟล์คอนฟิกกลาง: ไม่พบ - {CONFIG_PATH}")
        overall_ok = False
    else:
        print(f"ไฟล์คอนฟิกกลาง: มีอยู่ - {CONFIG_PATH}")
        try:
            config_text = CONFIG_PATH.read_bytes().decode("utf-8")
            status = get_rush_status(config_text)
        except (OSError, UnicodeDecodeError, ValueError) as error:
            print(f"  อ่านคอนฟิกไม่ได้: {error}")
            overall_ok = False
        else:
            if not status["block_exists"]:
                print("  บล็อก rush-search: ไม่พบในคอนฟิก")
                overall_ok = False
            else:
                print("  บล็อก rush-search: พบในคอนฟิก")
                print_field_status(status)
                if not all(info["ok"] for info in status["fields"].values()):
                    overall_ok = False

    if overall_ok:
        print("สรุป: การติดตั้งพร้อมใช้งานครบถ้วน")
        return 0
    print("สรุป: ยังติดตั้งไม่ครบ กรุณารันโดยไม่มี --check เพื่อติดตั้งให้ครบ")
    return 1


def do_install():
    print("=== ติดตั้ง rush-search เป็น MCP กลางของ OpenCode ===")
    opencode_prefix = resolve_opencode()
    if opencode_prefix is None:
        print(OPENCODE_MISSING_MESSAGE, file=sys.stderr)
        return 1

    if BINARY_PATH.is_file():
        print(f"ขั้นตอนที่ 1/4: พบไฟล์ปฏิบัติการแล้ว - {BINARY_PATH}")
    else:
        print(f"ขั้นตอนที่ 1/4: ยังไม่มีไฟล์ปฏิบัติการ กำลัง build แบบ release ({BINARY_PATH})")
        cargo_prefix = resolve_cargo()
        if cargo_prefix is None:
            print(CARGO_MISSING_MESSAGE, file=sys.stderr)
            return 1
        print("กำลัง build ด้วย Rust toolchain ... (ขั้นตอนนี้อาจใช้เวลาหลายนาที)")
        try:
            build_result = run_inherit(cargo_prefix + ["build", "--release"], cwd=str(REPO_ROOT))
        except FileNotFoundError:
            print(CARGO_MISSING_MESSAGE, file=sys.stderr)
            return 1
        except OSError as error:
            print(f"ไม่สามารถรันคำสั่ง build ได้: {error}", file=sys.stderr)
            print(CARGO_MISSING_MESSAGE, file=sys.stderr)
            return 1
        if build_result.returncode != 0:
            print("การ build ไม่สำเร็จ กรุณาดูข้อความผิดพลาดด้านบนแล้วรันตัวติดตั้งนี้อีกครั้ง", file=sys.stderr)
            return 1
        if not BINARY_PATH.is_file():
            print(f"build เสร็จแล้วแต่ยังไม่พบไฟล์ปฏิบัติการที่ {BINARY_PATH}", file=sys.stderr)
            return 1
        print(f"build สำเร็จ - {BINARY_PATH}")

    print("ขั้นตอนที่ 2/4: เตรียมโฟลเดอร์แคชและโฟลเดอร์ดาวน์โหลด")
    CACHE_DIR.mkdir(parents=True, exist_ok=True)
    DOWNLOAD_DIR.mkdir(parents=True, exist_ok=True)
    print(f"  - {CACHE_DIR}")
    print(f"  - {DOWNLOAD_DIR}")

    print("ขั้นตอนที่ 3/4: ลงทะเบียน MCP กลางของ OpenCode")
    try:
        registered, detail = mcp_registered(opencode_prefix)
    except (FileNotFoundError, subprocess.TimeoutExpired, OSError) as error:
        print(f"ตรวจสอบรายการ MCP ไม่ได้: {error}", file=sys.stderr)
        print(OPENCODE_MISSING_MESSAGE, file=sys.stderr)
        return 1
    if registered is True:
        print(f"  - rush-search ลงทะเบียนไว้แล้ว ข้ามการลงทะเบียนซ้ำ ({detail})")
    else:
        if detail and registered is None:
            print(f"  - ตรวจสอบรายการ MCP ไม่ได้ก่อนลงทะเบียน: {detail}")
        add_command = opencode_prefix + ["mcp", "add", "rush-search", "--global"]
        for env_name, env_value in MCP_ENV.items():
            add_command += ["--env", f"{env_name}={env_value}"]
        add_command += ["--", str(BINARY_PATH)]
        print("  - ยังไม่มี rush-search ใน OpenCode กำลังลงทะเบียนแบบ global ...")
        print("    (ตัวติดตั้งจะไม่ตั้ง RUSH_SEARCH_ALLOW_PRIVATE_HOSTS ค่าเริ่มต้น false ปลอดภัยกว่า)")
        try:
            add_result = run_capture(add_command, timeout=180)
        except (FileNotFoundError, subprocess.TimeoutExpired, OSError) as error:
            print(f"ลงทะเบียน MCP ไม่สำเร็จ: {error}", file=sys.stderr)
            print(OPENCODE_MISSING_MESSAGE, file=sys.stderr)
            return 1
        add_output = ((add_result.stdout or "") + "\n" + (add_result.stderr or "")).strip()
        if add_output:
            print(add_output)
        if add_result.returncode != 0:
            print("ลงทะเบียน MCP กลางไม่สำเร็จ กรุณาตรวจสอบว่า OpenCode CLI ใช้งานได้แล้วรันตัวติดตั้งนี้อีกครั้ง", file=sys.stderr)
            return 1
        print("  - ลงทะเบียน rush-search แบบ global สำเร็จ")

    print(f"ขั้นตอนที่ 4/4: ปรับคอนฟิกกลางให้บล็อก rush-search มี cwd/pool/protocol - {CONFIG_PATH}")
    config_existed = CONFIG_PATH.is_file()
    backup_created = False
    if config_existed:
        backup_created = ensure_backup()
        if backup_created:
            print(f"  - สำรองคอนฟิกเดิมไว้ที่: {BACKUP_PATH}")
        elif BACKUP_PATH.exists():
            print(f"  - มีไฟล์สำรองเดิมอยู่แล้ว คงไฟล์สำรองไว้ไม่เขียนทับ: {BACKUP_PATH}")
    changed = patch_config_file()
    if not config_existed:
        print("  - สร้างไฟล์คอนฟิกกลางใหม่พร้อมบล็อก rush-search แล้ว")
    elif changed:
        print("  - ปรับ/เพิ่มเฉพาะ cwd, pool และ protocol ในบล็อก rush-search แล้ว (รักษาค่าคอนฟิกอื่นทั้งหมด)")
    else:
        print("  - cwd, pool และ protocol ถูกต้องอยู่แล้ว ไม่มีการแก้ไขไฟล์คอนฟิก")
    if CONFIG_PATH.is_file():
        try:
            final_status = get_rush_status(CONFIG_PATH.read_bytes().decode("utf-8"))
        except (OSError, UnicodeDecodeError, ValueError) as error:
            print(f"ตรวจสอบคอนฟิกหลังติดตั้งไม่ได้: {error}", file=sys.stderr)
            return 1
        print_field_status(final_status)
        if not final_status["block_exists"] or not all(info["ok"] for info in final_status["fields"].values()):
            print("คอนฟิกหลังติดตั้งยังไม่ครบ กรุณาตรวจสอบไฟล์คอนฟิกแล้วรันตัวติดตั้งนี้อีกครั้ง", file=sys.stderr)
            return 1

    print("ติดตั้ง rush-search เป็น MCP กลางของ OpenCode สำเร็จ")
    print(f"  - ไฟล์ปฏิบัติการ: {BINARY_PATH}")
    print(f"  - โฟลเดอร์แคช: {CACHE_DIR}")
    print(f"  - โฟลเดอร์ดาวน์โหลด: {DOWNLOAD_DIR}")
    print(f"  - คอนฟิกกลาง: {CONFIG_PATH}")
    print("หมายเหตุ: ปิดและเปิด OpenCode ใหม่ (หรือเปิดเซสชันใหม่) เพื่อให้โหลด MCP กลางนี้")
    return 0


def main(argv=None):
    configure_output()
    parser = argparse.ArgumentParser(description="ติดตั้ง rush-search เป็น MCP กลางของ OpenCode")
    parser.add_argument("--check", action="store_true", help="รายงานสถานะโดยไม่แก้อะไร")
    args = parser.parse_args(argv)
    try:
        if args.check:
            return do_check()
        return do_install()
    except FileNotFoundError as error:
        print(f"ไม่พบคำสั่งที่จำเป็นสำหรับติดตั้ง: {error}", file=sys.stderr)
        print(OPENCODE_MISSING_MESSAGE, file=sys.stderr)
        print(CARGO_MISSING_MESSAGE, file=sys.stderr)
        return 1
    except subprocess.TimeoutExpired as error:
        print(f"คำสั่งที่ใช้เวลานานเกินกำหนด: {error}", file=sys.stderr)
        print("กรุณาตรวจสอบการเชื่อมต่อหรือรันตัวติดตั้งนี้อีกครั้ง", file=sys.stderr)
        return 1
    except (OSError, UnicodeDecodeError) as error:
        print(f"เกิดข้อผิดพลาดในการอ่านหรือเขียนไฟล์: {error}", file=sys.stderr)
        return 1
    except ValueError as error:
        print(str(error), file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
