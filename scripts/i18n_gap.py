#!/usr/bin/env python3
"""Find framework word-table strings missing from the zh catalogs.

Scans the `craft_ui::words!` tables of the craft-libs crates wordcraft links,
collects every (id, english) / plain english / count pair, then reports which
ones the zh-hans (and zh-hant) catalogs (common.tsv + wordcraft.tsv) do not
cover. Coverage = an `@id <id>` row, or a plain row whose English column
matches, or (for counts) an `@plural` row keyed by `one|other`.
"""
import re
import sys
from pathlib import Path

CL = Path(r"C:\Users\mingh\.cargo\git\checkouts\craft-libs-d830b991a08c6c3d\ad10c35\crates")
IR = Path(r"C:\Users\mingh\WorkBuddy\2026-11-04-22-01-17\wordcraft-hmos\external\craft-i18n\locales")

CRATES = [
    "automation", "color-ui", "dialogs", "draw", "font-manager", "menu",
    "pages", "print", "review", "table", "text", "ui-contract",
    "ui-panels", "ui-shell", "ui-widgets", "update",
]

SKIP_PARTS = {"tests", "test", "stories.rs", "trials.rs", "story.rs", "trial.rs",
              "mock", "gallery", "fixtures", "benches", "examples"}

# field lines inside a words! block:
#   name: "id" = "English";
#   name: template "id" = "English {x}";
#   name: count "id" = "one" | "other";
#   name: "English";                      (plain, no id)
#   name: template "English {x}";         (plain template)
#   name: in_context("ctx") = "English";  (context word)
FIELD = re.compile(
    r'^\s*(?P<name>[a-z_][a-z0-9_]*)\s*:\s*'
    r'(?P<kind>template\s+|count\s+)?'
    r'(?:"(?P<id>[^"]*)"\s*=\s*)?'
    r'(?:"(?P<en>[^"]*)"|(?P<en2>[^"]*)\s*\|\s*(?P<en3>[^"]*))\s*;'
)

def scan_words():
    words = []  # (crate, file, kind, id, english, other)
    for crate in CRATES:
        src = CL / crate / "src"
        if not src.is_dir():
            continue
        for rs in sorted(src.rglob("*.rs")):
            rel = rs.relative_to(CL).as_posix()
            if any(p in SKIP_PARTS for p in rel.split("/")):
                continue
            try:
                text = rs.read_text(encoding="utf-8")
            except Exception:
                continue
            if "words! {" not in text and "words!{" not in text:
                continue
            # crude block scan: from each `words! {` to matching closing at same indent
            in_block = False
            depth = 0
            for line in text.splitlines():
                if not in_block:
                    if re.search(r'words!\s*\{', line):
                        in_block = True
                        depth = line.count("{") - line.count("}")
                    continue
                depth += line.count("{") - line.count("}")
                m = FIELD.match(line)
                if m:
                    kind = (m.group("kind") or "").strip() or "plain"
                    wid = m.group("id") or ""
                    en = m.group("en") or m.group("en2") or ""
                    other = m.group("en3") or ""
                    if en:
                        words.append((crate, rel, kind, wid, en, other))
                if depth <= 0:
                    in_block = False
    return words

def load_catalog(locale):
    ids, ens, plurals = set(), set(), set()
    for name in ("common.tsv", "wordcraft.tsv"):
        p = IR / locale / name
        if not p.is_file():
            continue
        for line in p.read_text(encoding="utf-8").splitlines():
            if not line or line.startswith("#"):
                continue
            cols = line.split("\t")
            if len(cols) < 3:
                continue
            ctx, en, tr = cols[0], cols[1], cols[2]
            if ctx == "@id":
                ids.add(en)
            elif ctx == "@plural":
                plurals.add(en)
            else:
                ens.add(en)
    return ids, ens, plurals

def main():
    locale = sys.argv[1] if len(sys.argv) > 1 else "zh-hans"
    words = scan_words()
    ids, ens, plurals = load_catalog(locale)
    missing = []
    seen = set()
    for crate, rel, kind, wid, en, other in words:
        key = (wid, en)
        if key in seen:
            continue
        seen.add(key)
        if wid and wid in ids:
            continue
        if kind == "count":
            if f"{en}|{other}" in plurals:
                continue
        elif en in ens:
            continue
        missing.append((crate, rel, kind, wid, en, other))
    print(f"# {locale}: {len(words)} word-table entries scanned, {len(missing)} missing")
    for crate, rel, kind, wid, en, other in sorted(missing):
        loc = f"{rel}:{kind}" + (f":{wid}" if wid else "")
        print(f"{crate}\t{loc}\t{en}" + (f"\t{other}" if other else ""))

if __name__ == "__main__":
    main()