import argparse
import subprocess
from dataclasses import dataclass
from pathlib import Path

from gem5rs import dma_registers


@dataclass(frozen=True)
class DmaTree:
    path: Path
    plic = "/soc/interrupt-controller@c000000"
    mmio = 0x10001000
    shared = 0x87E00000
    device = f"/soc/dma@{mmio:x}"
    pool = f"/reserved-memory/buffer@{shared:x}"

    def cells(self, node: str, key: str) -> list[int]:
        output = subprocess.check_output(["fdtget", "-tx", self.path, node, key])
        return [int(cell, 16) for cell in output.split()]

    def put(self, node: str, key: str, *values: int) -> None:
        subprocess.run(
            ["fdtput", "-p", "-tx", self.path, node, key, *map(hex, values)], check=True
        )

    def put_string(self, node: str, key: str, value: str) -> None:
        subprocess.run(["fdtput", "-ts", self.path, node, key, value], check=True)

    def configure(self) -> None:
        self.put("/reserved-memory", "#address-cells", 2)
        self.put("/reserved-memory", "#size-cells", 2)
        self.put("/reserved-memory", "ranges")
        self.put(self.pool, "reg", 0, self.shared, 0, 0x200000)
        self.put(self.pool, "no-map")
        self.put(self.pool, "phandle", 100)
        self.put(self.device, "reg", 0, self.mmio, 0, dma_registers()["span"])
        self.put(self.device, "memory-region", *self.cells(self.pool, "phandle"))
        self.put(self.device, "interrupt-parent", *self.cells(self.plic, "phandle"))
        self.put(self.device, "interrupts", 1)
        self.put_string(self.device, "compatible", "gem5rs,memory-mover")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("dtb", type=Path)
    parser.add_argument("header", type=Path)
    args = parser.parse_args()
    DmaTree(args.dtb).configure()
    args.header.write_text(
        "".join(
            f"#define MOVER_{name.upper()} {value}\n"
            for name, value in dma_registers().items()
        )
    )
