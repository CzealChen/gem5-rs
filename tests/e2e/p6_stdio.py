import argparse
import asyncio
from pathlib import Path

from gem5rs._wire import decode_result


async def check_terminal(binary: Path, config: Path, report: Path) -> None:
    proc = await asyncio.create_subprocess_exec(
        binary,
        "--stdio",
        config,
        report,
        stdin=asyncio.subprocess.PIPE,
        stdout=asyncio.subprocess.PIPE,
    )
    assert proc.stdout is not None and proc.stdin is not None
    output = bytearray()
    prompt = b"\n# "
    try:
        async with asyncio.timeout(1800):
            output.extend(await proc.stdout.readuntil(prompt))
            for command, expected in (
                (b'tag=P6-TERM; echo "$tag-ONE"\n', b"\nP6-TERM-ONE\r\n"),
                (
                    b'case "$tag" in P6-TERM) echo "$tag-TWO";; esac\n',
                    b"\nP6-TERM-TWO\r\n",
                ),
            ):
                proc.stdin.write(command)
                await proc.stdin.drain()
                response = await proc.stdout.readuntil(prompt)
                assert expected in response, response
                output.extend(response)
            proc.stdin.write(b"exec /sbin/check-linux\n")
            await proc.stdin.drain()
            proc.stdin.close()
            output.extend(await proc.stdout.read())
            assert await proc.wait() == 0
    finally:
        if proc.returncode is None:
            proc.kill()
            await proc.wait()
    result = decode_result(report.read_text())
    assert result.exit_code == 0 and result.stop_reason.value == "exit"
    assert result.drain_complete and result.outstanding == 0
    assert output == bytes(c.value for c in result.console)
    assert b"LINUX-SELFTEST: PASS" in output and b"LINUX-SELFTEST: FAIL" not in output
    print(
        f"Interactive BusyBox returned both command results and shut down after {result.stats.committed} instructions"
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("binary", type=Path)
    parser.add_argument("config", type=Path)
    parser.add_argument("report", type=Path)
    args = parser.parse_args()
    asyncio.run(check_terminal(args.binary, args.config, args.report))
