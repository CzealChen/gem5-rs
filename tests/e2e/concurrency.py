import sys
from threading import Event, Thread

from gem5rs import Address, Board, FixedRam, Read, RunLimit, StopReason, Tick, Traffic


def check_python_progress_during_simulation() -> None:
    board = Board()
    source = board.add(Traffic([Read(Tick(0), Address(0), 1)] * 8192))
    ram = board.add(FixedRam(64, Tick(10), 1))
    board.connect(source.requests, ram.input)
    machine = board.build()
    ready, start, finished, progressed = Event(), Event(), Event(), Event()

    def observe() -> None:
        ready.set()
        start.wait()
        if not finished.is_set():
            progressed.set()

    worker = Thread(target=observe)
    interval = sys.getswitchinterval()
    try:
        sys.setswitchinterval(60)
        worker.start()
        ready.wait()
        start.set()
        result = machine.run(RunLimit(events=1_000_000, trace=False))
        finished.set()
    finally:
        finished.set()
        start.set()
        sys.setswitchinterval(interval)
        worker.join()
    assert progressed.is_set(), "simulation prevented Python thread progress"
    assert result.stop_reason == StopReason.IDLE
    assert result.stats.reads == 8192


if __name__ == "__main__":
    check_python_progress_during_simulation()
