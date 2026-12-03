"""Verify the package artifacts available to an installed consumer."""

import importlib.machinery
import importlib.util
import pickle
import sys
from importlib import resources
from pathlib import Path

import gem5rs


def main() -> None:
    assert sys.prefix != sys.base_prefix, sys.prefix
    assert gem5rs.__file__ is not None
    package = Path(gem5rs.__file__).resolve().parent
    assert package == Path(__file__).resolve().parent / "gem5rs", package
    spec = importlib.util.find_spec("gem5rs._native")
    assert spec is not None and spec.origin is not None, spec
    assert isinstance(spec.loader, importlib.machinery.ExtensionFileLoader), spec
    assert Path(spec.origin).resolve().parent == package, spec.origin
    files = resources.files(gem5rs)
    for name in ("py.typed", "_native.pyi"):
        assert files.joinpath(name).is_file(), f"Wheel is missing gem5rs/{name}"
    assert {
        "BlockingCore",
        "FiveStageCore",
        "CoreHandle",
        "Interconnect",
        "LayerStatistics",
        "CpuStatistics",
        "TargetStatistics",
    } <= set(gem5rs.__all__)
    assert all(
        not hasattr(gem5rs, name) for name in ("Rv64Core", "Router", "RouterHandle")
    )
    for cls in (gem5rs.ConfigurationError, gem5rs.SimulationError):
        assert cls.__module__ == "gem5rs._native", cls.__module__
        assert pickle.loads(pickle.dumps(cls)) is cls
        restored = pickle.loads(pickle.dumps(cls("diagnostic")))
        assert type(restored) is cls and restored.args == ("diagnostic",)
    print(
        f"Wheel verified: interpreter={sys.executable} package={package} native={spec.origin}"
    )


if __name__ == "__main__":
    main()
