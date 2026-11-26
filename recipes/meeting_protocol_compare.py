"Local, aggregate-only comparison; neither the input nor the texts are printed."

import argparse
import json
import re
from pathlib import Path
from zipfile import ZipFile


ITEM = re.compile(r"^\s*(?:[-*•–]|[0-9]+[.)])\s+(.+)$")
SUMMARY_SUFFIX = "-Summary.txt"


def terms(text: str) -> set[str]:
    # Prefixes recover some inflected forms without sending text to any service.
    return {word[:5] for word in re.findall(r"[^\W\d_]+", text.casefold()) if len(word) >= 4}


def overlaps(left: set[str], right: set[str]) -> bool:
    shared = len(left & right)
    return shared >= 2 and 3 * shared >= min(len(left), len(right))


def compare(zip_path: Path, drafts: Path) -> None:
    with ZipFile(zip_path) as archive:
        names = [
            n for n in archive.namelist()
            if n.lower().endswith(".txt") and not n.lower().endswith(SUMMARY_SUFFIX.lower())
            and not any(part.startswith(".") or part.lower() == "__macosx" for part in n.split("/"))
        ]
        if len(names) != 5:
            raise ValueError("expected five transcript members")
        for i, transcript in enumerate(names, 1):
            stem = transcript[:-4]
            paired = [n for n in archive.namelist()
                      if n.endswith(SUMMARY_SUFFIX)
                      and (stem == n.removesuffix(SUMMARY_SUFFIX)
                           or stem.startswith(n.removesuffix(SUMMARY_SUFFIX) + "-"))]
            if len(paired) != 1:
                raise ValueError("expected a unique paired summary")
            (summary,) = paired
            with archive.open(summary) as member:
                raw = member.read(512 * 1024 + 1)
            if len(raw) > 512 * 1024:
                raise ValueError("summary too large")
            baseline = [
                terms(item[1]) for line in raw.decode("utf-8-sig").splitlines()
                if (item := ITEM.match(line))
            ]
            print(f"meeting={i} summary_list_items={len(baseline)}", end=" ")
            artifact = drafts / f"{i}-draft.json"
            if not artifact.exists():
                print("comparison=no_draft")
                continue
            items = json.loads(artifact.read_text(encoding="utf-8"))
            groups = {k: [terms(item['statement']) for item in items[k]] for k in ("decisions", "tasks", "questions")}
            candidate = sum(groups.values(), [])
            found = sum(any(overlaps(ref, draft) for draft in candidate) for ref in baseline)
            hits = [sum(any(overlaps(ref, draft) for ref in baseline) for draft in group) for group in groups.values()]
            print(f"summary_items_with_overlap={found} summary_items_without_overlap={len(baseline)-found} "
                  f"draft_items_with_overlap={sum(hits)}/{len(candidate)} by_decisions_tasks_questions={','.join(map(str, hits))}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    parser.add_argument("drafts", type=Path)
    args = parser.parse_args()
    try:
        compare(args.archive, args.drafts)
    except (OSError, ValueError, KeyError, TypeError):
        parser.exit(1, "Could not compare the five paired summaries and local draft artifacts.\n")
