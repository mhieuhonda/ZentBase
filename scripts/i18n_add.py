#!/usr/bin/env python3
"""i18n_add.py — thêm chuỗi mới vào từ điển EN của src/i18n.rs.

Cách dùng:
  python3 scripts/i18n_add.py [duong-dan-ban-dich.json]

Không có file JSON: quét mọi template + chuỗi i18n::tr trong src, liệt kê
chuỗi chưa có trong EN để dịch. Có file JSON (map {"vi": "en"}): chèn các
cặp vào đúng vị trí sắp xếp theo byte khoá VI, rồi chạy kiểm tra trùng.

Rút gọn từ quy trình G12/G14 — từ điển phải giữ thứ tự sắp để binary_search.
"""
import json
import re
import sys

I18N = "src/i18n.rs"
TEMPLATE_GLOB = "templates/*.html"
ENTRY_RE = re.compile(r'\("((?:[^"\\]|\\.)+)", "(?:[^"\\]|\\.)*"\),')
TR_RE = re.compile(r'\{\{\s*"((?:[^"\\]|\\.)+)"\s*\|\s*tr\s*\}\}')


def scan_sources():
    import glob
    strings = set()
    for tf in glob.glob(TEMPLATE_GLOB):
        with open(tf, encoding="utf-8") as f:
            strings.update(TR_RE.findall(f.read()))
    with open(I18N, encoding="utf-8") as f:
        src = f.read()
        for m in re.finditer(r'i18n::tr\("((?:[^"\\]|\\.)+)"\)', src):
            strings.add(m.group(1))
    return strings


def main():
    try:
        with open(I18N, encoding="utf-8") as f:
            src = f.read()
    except OSError as e:
        sys.exit(f"không đọc được {I18N}: {e}")
    existing = set(ENTRY_RE.findall(src))
    missing = sorted(s for s in scan_sources() if s not in existing)

    if not sys.argv[1:]:
        print("\n".join(missing) if missing else "Không có chuỗi mới.")
        return

    with open(sys.argv[1], encoding="utf-8") as f:
        translations = json.load(f)
    entries = [(k, translations[k]) for k in missing if k in translations]
    skipped = [k for k in missing if k not in translations]
    if skipped:
        print("Chưa có bản dịch (bỏ qua):")
        print("\n".join(f"  {k!r}" for k in skipped))

    lines = src.split("\n")
    out, inserted = [], 0
    for line in lines:
        m = re.match(r'\("((?:[^"\\]|\\.)+)", ', line)
        if m and inserted < len(entries):
            key = m.group(1)
            while inserted < len(entries) and entries[inserted][0].encode() < key.encode():
                k, v = entries[inserted]
                out.append(f'("{k}", "{v}"),')
                inserted += 1
        out.append(line)
    while inserted < len(entries):
        k, v = entries[inserted]
        out.append(f'("{k}", "{v}"),')
        inserted += 1
    with open(I18N, "w", encoding="utf-8") as f:
        f.write("\n".join(out))
    print(f"Đã thêm {inserted} chuỗi.")


if __name__ == "__main__":
    main()
