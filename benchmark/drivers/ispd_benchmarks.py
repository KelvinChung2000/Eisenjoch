"""Manage local ISPD 2016/2017 FPGA placement contest benchmarks."""

import json
import re
import shutil
import sys
import tarfile
import urllib.request
from dataclasses import asdict, dataclass
from enum import StrEnum
from pathlib import Path
from typing import Annotated, Any

import typer
from bookshelf import data_lines

DEFAULT_ROOT = Path(__file__).resolve().parents[1] / "ispd"

REQUIRED_FILE_TYPES = ("aux", "nodes", "nets", "pl", "scl", "wts", "shapes", "lib")
README_NAMES = ("README", "README.txt", "readme.txt")
CLOCK_METADATA_HINTS = ("clock", "half-column", "region", "bufg", "bram")


class Year(StrEnum):
    Y2016 = "2016"
    Y2017 = "2017"


OFFICIAL_BENCHMARKS = {
    Year.Y2016: {
        f"FPGA{i:02d}": f"https://www.ispd.cc/contests/17/downloads/2016/FPGA{i:02d}.tar.gz"
        for i in range(1, 13)
    },
    Year.Y2017: {
        f"clk_design{i}": f"https://www.ispd.cc/contests/17/clk_design{i}.tar.gz"
        for i in range(1, 6)
    },
}


@dataclass(frozen=True, kw_only=True)
class Validation:
    errors: list[str]
    warnings: list[str]


@dataclass(frozen=True, kw_only=True)
class Manifest:
    """What a local benchmark tree holds. All paths are relative to the dataset root folder."""

    year: str
    name: str
    archive_name: str
    source_url: str
    dataset_root: str
    files: dict[str, str | None]
    bookshelf: dict[str, Any]
    clock_metadata: dict[str, str | list[int]]
    validation: Validation
    schema_version: int = 1

    @classmethod
    def load(cls, path: Path) -> Manifest:
        data = json.loads(path.read_text())
        return cls(**data | {"validation": Validation(**data["validation"])})

    def problems(self, *, strict: bool) -> list[str]:
        warnings = self.validation.warnings if strict else []
        return self.validation.errors + warnings


def archive_path(root: Path, year: Year, name: str) -> Path:
    return root / "raw" / year / f"{name}.tar.gz"


def extracted_path(root: Path, year: Year, name: str) -> Path:
    return root / "extracted" / year / name


def manifest_path(root: Path, year: Year, name: str) -> Path:
    return root / "manifests" / year / f"{name}.json"


def index_path(root: Path) -> Path:
    return root / "index.json"


def ensure_layout(root: Path) -> None:
    for folder in ("raw", "extracted", "manifests"):
        for year in Year:
            (root / folder / year).mkdir(parents=True, exist_ok=True)


def dump_json(path: Path, data: dict[str, Any]) -> None:
    path.write_text(json.dumps(data, indent=2, sort_keys=True) + "\n")


def import_benchmark(
    root: Path,
    year: Year,
    name: str,
    *,
    force: bool = False,
    skip_extract: bool = False,
) -> Manifest:
    if not skip_extract:
        archive = archive_path(root, year, name)
        if not archive.exists():
            raise FileNotFoundError(f"missing archive: {archive}")
        extract_archive(archive, extracted_path(root, year, name), force=force)
    manifest = inspect_benchmark(root, year, name)
    dump_json(manifest_path(root, year, name), asdict(manifest))
    return manifest


def extract_archive(archive: Path, destination: Path, *, force: bool) -> None:
    if destination.exists():
        if not force:
            return
        shutil.rmtree(destination)
    destination.mkdir(parents=True)
    with tarfile.open(archive, "r:gz") as tar:
        tar.extractall(destination, filter="data")


def inspect_benchmark(root: Path, year: Year, name: str) -> Manifest:
    source_root = extracted_path(root, year, name)
    if not source_root.exists():
        raise FileNotFoundError(f"missing extracted benchmark directory: {source_root}")

    dataset_root = find_dataset_root(source_root)
    files, warnings = discover_files(dataset_root)
    aux, nodes, nets, pl, scl = (
        files[kind] for kind in ("aux", "nodes", "nets", "pl", "scl")
    )
    readme = files["README"] if year == Year.Y2017 else None
    aux_references = parse_aux(aux) if aux else []
    present = {path.name for path in files.values() if path}
    errors = [
        f"missing required file: {kind}"
        for kind in REQUIRED_FILE_TYPES
        if files[kind] is None
    ] + [
        f"aux references missing file: {reference}"
        for reference in aux_references
        if not (dataset_root / reference).exists()
        and Path(reference).name not in present
    ]

    def relative(path: Path) -> str:
        return str(path.resolve().relative_to(root.resolve()))

    return Manifest(
        year=year,
        name=name,
        archive_name=f"{name}.tar.gz",
        source_url=OFFICIAL_BENCHMARKS[year][name],
        dataset_root=relative(dataset_root),
        files={kind: relative(path) if path else None for kind, path in files.items()},
        bookshelf={
            "aux_references": aux_references,
            "nodes": summarize_nodes(nodes) if nodes else {},
            "nets": summarize_nets(nets) if nets else {},
            "placement": summarize_placement(pl) if pl else {},
            "layout": summarize_layout(scl) if scl else {},
        },
        clock_metadata=parse_clock_metadata(readme) if readme else {},
        validation=Validation(errors=errors, warnings=warnings),
    )


def find_dataset_root(source_root: Path) -> Path:
    """An archive may hold its files in one top folder."""
    children = [path for path in source_root.iterdir() if path.is_dir()]
    candidates = [source_root, *(children if len(children) == 1 else [])]
    return next((path for path in candidates if any(path.glob("*.aux"))), source_root)


def discover_files(dataset_root: Path) -> tuple[dict[str, Path | None], list[str]]:
    """The first file of each kind, and a warning for each further one of a required kind."""
    warnings: list[str] = []
    found: dict[str, Path] = {}
    for path in sorted(path for path in dataset_root.rglob("*") if path.is_file()):
        kind = path.suffix.lower().lstrip(".")
        if kind in found:
            warnings.append(f"multiple {kind} files found; using {found[kind].name}")
        elif kind in REQUIRED_FILE_TYPES:
            found[kind] = path
        if path.name in README_NAMES:
            found.setdefault("README", path)
        elif path.name == "design.dcp":
            found.setdefault("design.dcp", path)
    kinds = (*REQUIRED_FILE_TYPES, "README", "design.dcp")
    return {kind: found.get(kind) for kind in kinds}, warnings


def parse_aux(path: Path) -> list[str]:
    return [
        token
        for line in data_lines(path)
        for token in line.replace(":", " ").split()
        if "." in token
    ]


def header_count(lines: list[str], header: str) -> int | None:
    """The number in the last line that starts with *header*."""
    values = [re.search(r"-?\d+", line) for line in lines if line.startswith(header)]
    return int(values[-1].group()) if values and values[-1] else None


def summarize_nodes(path: Path) -> dict[str, int | None]:
    lines = list(data_lines(path))
    headers = ("NumNodes", "NumTerminals")
    return {
        "num_nodes": header_count(lines, "NumNodes"),
        "num_terminals": header_count(lines, "NumTerminals"),
        "data_lines": sum(
            re.match(r"[A-Za-z]", line) is not None and not line.startswith(headers)
            for line in lines
        ),
    }


def summarize_nets(path: Path) -> dict[str, int | None]:
    lines = list(data_lines(path))
    return {
        "num_nets": header_count(lines, "NumNets"),
        "num_pins": header_count(lines, "NumPins"),
        "net_degree_entries": sum(line.startswith("NetDegree") for line in lines),
    }


def summarize_placement(path: Path) -> dict[str, int | None]:
    entries = [parts for parts in map(str.split, data_lines(path)) if len(parts) >= 4]
    xs = [int(x) for _, x, *_ in entries if is_integer(x)]
    ys = [int(y) for _, _, y, *_ in entries if is_integer(y)]
    return {
        "num_entries": len(entries),
        "fixed_count": sum("FIXED" in "".join(parts[4:]).upper() for parts in entries),
        "min_x": min(xs, default=None),
        "min_y": min(ys, default=None),
        "max_x": max(xs, default=None),
        "max_y": max(ys, default=None),
    }


def is_integer(text: str) -> bool:
    return re.fullmatch(r"[+-]?\d+", text) is not None


def summarize_layout(path: Path) -> dict[str, int]:
    text = path.read_text()
    summary = {
        "site_count": len(re.findall(r"^\s*SITE\s+", text, re.MULTILINE)),
        "resource_count": len(re.findall(r"^\s*RESOURCES?\s+", text, re.MULTILINE)),
        "sitemap_rows": len(re.findall(r"^\s*SITEMAP\s+", text, re.MULTILINE)),
    }
    for key in ("width", "height"):
        match = re.search(rf"\b{key}\b\s*[:=]?\s*(\d+)", text, re.IGNORECASE)
        if match:
            summary[key] = int(match.group(1))
    return summary


def parse_clock_metadata(path: Path) -> dict[str, str | list[int]]:
    """The `key: value` lines of a 2017 README that are about clocking.

    A value whose digits all belong to integers becomes a list of integers.
    """
    metadata: dict[str, str | list[int]] = {}
    for line in map(str.strip, path.read_text().splitlines()):
        match = re.match(r"([A-Za-z0-9 _()/.-]+?)\s*[:=]\s*(.+)", line)
        if not match or not any(hint in line.lower() for hint in CLOCK_METADATA_HINTS):
            continue
        name, value = match.groups()
        key = re.sub(r"[^a-z0-9]+", "_", name.lower()).strip("_")
        integers = re.findall(r"-?\d+", value)
        is_numeric = integers and "".join(integers) == re.sub(r"[^0-9-]", "", value)
        metadata[key] = [int(token) for token in integers] if is_numeric else value
    return metadata


def write_index(root: Path) -> None:
    """Catalogue every manifest below *root*."""
    benchmarks = []
    for path in sorted((root / "manifests").glob("*/*.json")):
        manifest = Manifest.load(path)
        benchmarks.append(
            {
                "year": manifest.year,
                "name": manifest.name,
                "source_url": manifest.source_url,
                "manifest_path": str(path.relative_to(root)),
                "dataset_root": manifest.dataset_root,
                "errors": manifest.validation.errors,
                "warnings": manifest.validation.warnings,
            }
        )
    dump_json(index_path(root), {"schema_version": 1, "benchmarks": benchmarks})


app = typer.Typer(help="Manage local ISPD 2016/2017 FPGA contest benchmark datasets.")

YearOption = Annotated[Year, typer.Option(help="Contest year to operate on")]
NamesOption = Annotated[
    str | None, typer.Option(help="Comma-separated benchmark names (default: all)")
]
AllOption = Annotated[
    bool, typer.Option("--all", help="All official benchmarks of the year, the default")
]


@app.callback()
def dataset_root(
    ctx: typer.Context,
    root: Annotated[Path, typer.Option(help="Benchmark root folder")] = DEFAULT_ROOT,
) -> None:
    ctx.obj = root.resolve()


def prepared_root(ctx: typer.Context) -> Path:
    root: Path = ctx.obj
    ensure_layout(root)
    return root


def selected_benchmarks(year: Year, names: str | None) -> list[str]:
    available = OFFICIAL_BENCHMARKS[year]
    if not names:
        return list(available)
    selected = [name.strip() for name in names.split(",") if name.strip()]
    unknown = sorted(set(selected) - available.keys())
    if unknown:
        sys.exit(f"unknown {year} benchmark(s): {', '.join(unknown)}")
    return selected


@app.command("list")
def list_benchmarks(ctx: typer.Context) -> None:
    """List official and local benchmark status."""
    root = prepared_root(ctx)
    index = index_path(root)
    entries = json.loads(index.read_text())["benchmarks"] if index.exists() else []
    valid = {(entry["year"], entry["name"]) for entry in entries if not entry["errors"]}
    for year, benchmarks in OFFICIAL_BENCHMARKS.items():
        print(year)
        for name, url in benchmarks.items():
            raw = archive_path(root, year, name).exists()
            extracted = extracted_path(root, year, name).exists()
            status = " ".join(
                (
                    "raw" if raw else "missing-raw",
                    "extracted" if extracted else "missing-extracted",
                    "manifest-ok" if (year, name) in valid else "manifest-missing",
                )
            )
            print(f"  {name:<12} {status:<40} {url}")


@app.command()
def fetch(
    ctx: typer.Context,
    *,
    year: YearOption,
    benchmarks: NamesOption = None,
    all_benchmarks: AllOption = False,  # noqa: ARG001 - states the default
    force: Annotated[
        bool, typer.Option("--force", help="Re-download existing archives")
    ] = False,
) -> None:
    """Download official benchmark archives."""
    root = prepared_root(ctx)
    failed = False
    for name in selected_benchmarks(year, benchmarks):
        url = OFFICIAL_BENCHMARKS[year][name]
        archive = archive_path(root, year, name)
        if archive.exists() and not force:
            print(f"skip {name}: archive already exists at {archive}")
            continue
        print(f"fetch {name}: {url}")
        try:
            urllib.request.urlretrieve(url, archive)  # noqa: S310 - the URL is an https constant
        except OSError as error:
            failed = True
            print(f"error {name}: failed to download {url}: {error}", file=sys.stderr)
    if failed:
        raise typer.Exit(1)


@app.command("import")
def import_benchmarks(
    ctx: typer.Context,
    *,
    year: YearOption,
    benchmarks: NamesOption = None,
    all_benchmarks: AllOption = False,  # noqa: ARG001 - states the default
    skip_extract: Annotated[
        bool, typer.Option("--skip-extract", help="Use the folders already extracted")
    ] = False,
    force: Annotated[
        bool, typer.Option("--force", help="Re-extract and regenerate manifests")
    ] = False,
) -> None:
    """Extract archives and generate normalized manifests."""
    root = prepared_root(ctx)
    failed = False
    for name in selected_benchmarks(year, benchmarks):
        try:
            import_benchmark(root, year, name, force=force, skip_extract=skip_extract)
        except (OSError, ValueError, tarfile.TarError) as error:
            failed = True
            print(f"error {name}: {error}", file=sys.stderr)
        else:
            print(f"imported {year}/{name}")
    write_index(root)
    if failed:
        raise typer.Exit(1)


@app.command()
def validate(
    ctx: typer.Context,
    *,
    year: YearOption,
    benchmarks: NamesOption = None,
    all_benchmarks: AllOption = False,  # noqa: ARG001 - states the default
    strict: Annotated[
        bool, typer.Option("--strict", help="Treat warnings as validation failures")
    ] = False,
) -> None:
    """Validate extracted benchmark trees and manifests."""
    root = prepared_root(ctx)
    failed = False
    for name in selected_benchmarks(year, benchmarks):
        try:
            manifest = inspect_benchmark(root, year, name)
        except (OSError, ValueError) as error:
            failed = True
            print(f"invalid {year}/{name}: {error}", file=sys.stderr)
            continue
        problems = manifest.problems(strict=strict)
        failed |= bool(problems)
        print(
            f"{'invalid' if problems else 'ok'} {year}/{name}: "
            f"{len(manifest.validation.errors)} errors, "
            f"{len(manifest.validation.warnings)} warnings"
        )
    if failed:
        raise typer.Exit(1)


if __name__ == "__main__":
    app()
