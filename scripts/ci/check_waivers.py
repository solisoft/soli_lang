"""Check the recorded scope and review date of each cargo-audit waiver."""
from datetime import date
from pathlib import Path
import subprocess
import sys
import tomllib

ROOT = Path(__file__).resolve().parents[2]


def load(path):
    return tomllib.loads((ROOT / path).read_text())


def problems(ignored, reviews, locks, today):
    if len(set(ignored)) != len(ignored):
        yield "Duplicate waiver in .cargo/audit.toml"
    for advisory in sorted(set(ignored) ^ reviews.keys()):
        yield f"{advisory}: waiver and review records differ"
    for advisory, review in reviews.items():
        days = (today - review["reviewed"]).days
        if not review["owner"].strip() or not 0 <= days < 90:
            yield f"{advisory}: missing owner or review due ({days} days)"
        package = review["package"]
        actual = {}
        for path, packages in locks.items():
            versions = sorted({p["version"] for p in packages if p["name"] == package})
            if versions:
                actual[path] = versions
        if not actual or actual != review["locks"]:
            yield f"{advisory}: review {package} in the tracked lockfiles ({actual})"


def main():
    ignored = load(".cargo/audit.toml")["advisories"]["ignore"]
    reviews = load(".cargo/waivers.toml")
    tracked = subprocess.check_output(
        ["git", "ls-files", "-z", "*Cargo.lock"], cwd=ROOT, text=True
    )
    locks = {path: load(path)["package"] for path in tracked.split("\0") if path}
    failures = list(problems(ignored, reviews, locks, date.today()))
    for failure in failures:
        print(failure)
    print(f"Reviewed scope of {len(reviews)} waivers across {len(locks)} lockfiles")
    return int(bool(failures))


if __name__ == "__main__":
    sys.exit(main())
