"""Read complete measurements, isolating errors to the affected row or job."""
import argparse
import csv
import json
import os
import stat
import sys
from pathlib import Path


def open_regular(path):
    fd = os.open(path, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW)
    stream = os.fdopen(fd, encoding="utf-8", errors="replace")
    if not stat.S_ISREG(os.fstat(fd).st_mode):
        stream.close()
        raise ValueError("expected regular file")
    return stream


def measurement(header, line):
    fields = next(csv.reader([line], strict=True))
    if len(fields) != len(header):
        raise ValueError("wrong number of fields")
    row = dict(zip(header, fields))
    sample = {"version": 1, "event": row.pop("event")}
    for key in ("job_id", "unix_ms", "elapsed_ms"):
        sample[key] = int(row.pop(key))
    counters = {key: int(v) if v else None for key, v in row.items()}
    sample["cgroup"] = counters if any(v is not None for v in counters.values()) else None
    return sample


def rows(path, job_id):
    with open_regular(path) as stream:
        header = None
        if path.suffix == ".csv":
            header = next(csv.reader(stream, strict=True), [])
            required = {"job_id", "event", "unix_ms", "elapsed_ms"}
            if not required.issubset(header) or len(set(header)) != len(header):
                raise ValueError("invalid metrics header")
        for number, line in enumerate(stream, 2 if header else 1):
            if not line.endswith("\n"):
                break
            try:
                row = measurement(header, line) if header else json.loads(line)
                if not isinstance(row, dict) or row.get("job_id") != job_id:
                    raise ValueError("unexpected job ID")
                yield row
            except (ValueError, RecursionError, csv.Error) as error:
                print(f"{path}:{number}: {error}", file=sys.stderr)


def metadata(root, job_id):
    path = root / "records" / f"{job_id}.json"
    try:
        with open_regular(path) as stream:
            record = json.load(stream)
        if not isinstance(record, dict) or record.get("id") != job_id:
            raise ValueError("unexpected job ID")
        return record
    except FileNotFoundError:
        return {}
    except (ValueError, RecursionError, OSError) as error:
        print(f"{path}: {error}", file=sys.stderr)
        return {}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path, help="Daemon data directory")
    parser.add_argument("--samples", action="store_true")
    args = parser.parse_args()
    for directory in sorted(args.root.glob("jobs/*/.rlurmd")):
        path = directory / "metrics.csv"
        if not path.exists():
            path = directory / "metrics.jsonl"
            if not path.exists():
                continue
        try:
            job_id = int(directory.parent.name)
            last = None
            for row in rows(path, job_id):
                if args.samples:
                    print(json.dumps(row))
                last = row
            if not args.samples and last is not None:
                print(json.dumps({**metadata(args.root, job_id), **last}))
        except (OSError, ValueError, csv.Error) as error:
            print(f"{path}: {error}", file=sys.stderr)


if __name__ == "__main__":
    main()
