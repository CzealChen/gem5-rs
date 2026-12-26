use super::*;
use crate::clock::CpuClock;
use crate::cpu::BlockingCore;
use crate::sim::component::{Component, DrainStatus, EventContext};

#[derive(Default)]
struct Counter {
    value: u64,
    draining: bool,
}

impl Component for Counter {
    type Event = ();

    fn startup(&mut self, ctx: &mut EventContext<()>) -> Result<(), String> {
        ctx.schedule(Tick(1), ())
    }

    fn handle(&mut self, (): (), ctx: &mut EventContext<()>) -> Result<(), String> {
        self.value += 1;
        if !self.draining {
            ctx.schedule(Tick(ctx.now().0 + 1), ())?;
        }
        Ok(())
    }

    fn begin_drain(&mut self) {
        self.draining = true;
    }
    fn end_drain(&mut self) {
        self.draining = false;
    }
    fn drain_status(&self) -> DrainStatus {
        if self.value == 2 {
            DrainStatus::Drained
        } else {
            DrainStatus::Pending
        }
    }
    fn save(&self) -> Result<serde_json::Value, String> {
        Ok(self.value.into())
    }
    fn restore(&mut self, state: serde_json::Value) -> Result<(), String> {
        self.value = state.as_u64().ok_or("invalid count")?;
        Ok(())
    }
    fn counters(&self) -> Counters {
        [("value".into(), self.value)].into()
    }
}

#[test]
fn component_checkpoint_waits_for_drain_and_does_not_replay_startup() {
    let build = |name: &str| {
        let mut system = System::new(vec![0]).unwrap();
        system
            .add_cpu_source(
                0,
                10,
                BlockingCore::new(0, 0, CpuClock::new(Tick(1)).unwrap()),
            )
            .unwrap();
        system.register_component(name, Counter::default()).unwrap();
        system
    };
    let limit = RunLimits {
        events: 1,
        ticks: 9,
    };
    let mut saved = None;
    let expected = build("counter")
        .run_controlled(limit, None, |events, tick, system| match events {
            1 => {
                assert!(system.save(events, tick).is_err());
                system.begin_checkpoint_drain(tick)?;
                Ok(Some(limit))
            }
            2 if saved.is_none() => {
                assert!(system.checkpoint_ready());
                system.end_checkpoint_drain();
                saved = Some(serde_json::to_vec(&system.save(events, tick)?).unwrap());
                Ok(Some(limit))
            }
            _ => Ok(None),
        })
        .unwrap();
    assert_eq!(expected.layers["component/counter"]["value"], 2);
    let bytes = saved.unwrap();
    let resume = |name: &str| {
        build(name).run_controlled(
            limit,
            Some(serde_json::from_slice(&bytes).unwrap()),
            |_, _, _| Ok(None),
        )
    };
    assert_eq!(resume("counter").unwrap(), expected);
    assert!(resume("other").is_err());
}
