#!/usr/bin/env bash
cd "$(dirname "$0")" || exit 1

if command -v python3 >/dev/null 2>&1; then
    python3 scripts/bootstrap.py "$@"
    status=$?
elif command -v python >/dev/null 2>&1; then
    python scripts/bootstrap.py "$@"
    status=$?
else
    echo "ไม่พบ Python ในเครื่องนี้ กรุณาติดตั้ง Python 3 จาก https://www.python.org/downloads/ แล้วรันไฟล์นี้อีกครั้ง"
    exit 1
fi

if [ "$status" -eq 0 ]; then
    echo "ติดตั้ง rush-search สำเร็จ"
else
    echo "ติดตั้ง rush-search ไม่สำเร็จ รหัสข้อผิดพลาด $status กรุณาดูข้อความด้านบน"
fi

exit "$status"
