from gem5rs import Machine, Paused, RunResult, SimulationError


def check_segmented_drain(
    machine: Machine,
    before: Paused,
    drained: Paused,
    saved: bytes,
    expected: RunResult,
    events: int,
) -> None:
    with machine.start() as stepped:
        if stepped.advance(events=events, until=before.tick) != before:
            raise ValueError("pause boundary changed before segmented drain")
        try:
            stepped.checkpoint()
        except SimulationError as error:
            if "not at a drained CPU boundary" not in str(error):
                raise
        else:
            raise ValueError("checkpoint accepted an in-flight transaction")
        step = before
        while step.events < drained.events:
            if stepped.drain(events=0) != step:
                raise ValueError("zero budget changed the drain boundary")
            following = stepped.drain(events=1)
            if (
                not isinstance(following, Paused)
                or following.events != step.events + 1
                or following.tick < step.tick
            ):
                raise ValueError(f"invalid drain step: {step}, {following}")
            step = following
        if (
            step != drained
            or stepped.drain(events=0) != drained
            or stepped.drain(events=1) != drained
        ):
            raise ValueError(f"segmented drain changed the boundary: {step}, {drained}")
        if stepped.checkpoint() != saved:
            raise ValueError("segmented drain changed the checkpoint")
        if stepped.advance(events=events) != expected:
            raise ValueError("segmented drain changed continuation")
