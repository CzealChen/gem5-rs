use gem5rs::clock::Tick;
use gem5rs::memory::{RunLimits, StopReason, System};
use gem5rs::sim::component::{Component, EventContext};
use std::cell::RefCell;

#[derive(Clone, Copy)]
enum Pulse {
    Begin,
    End,
}

struct Timer<'a> {
    fired: u64,
    log: &'a RefCell<Vec<(String, u64)>>,
    fail: bool,
}

impl Component for Timer<'_> {
    type Event = Pulse;

    fn counters(&self) -> gem5rs::sim::Counters {
        [("pulses".into(), self.fired)].into()
    }

    fn init(&mut self, name: &str) -> Result<(), String> {
        self.log.borrow_mut().push((format!("init {name}"), 0));
        if self.fail {
            return Err("invalid timer".into());
        }
        Ok(())
    }

    fn startup(&mut self, ctx: &mut EventContext<Pulse>) -> Result<(), String> {
        self.log
            .borrow_mut()
            .push((format!("start {}", ctx.name()), ctx.now().0));
        ctx.schedule(Tick(5), Pulse::Begin)?;
        ctx.schedule(Tick(8), Pulse::End)
    }

    fn handle(&mut self, event: Pulse, ctx: &mut EventContext<Pulse>) -> Result<(), String> {
        self.fired += 1;
        let kind = match event {
            Pulse::Begin => "begin",
            Pulse::End => "end",
        };
        self.log
            .borrow_mut()
            .push((format!("{kind} {}", ctx.name()), ctx.now().0));
        if matches!(event, Pulse::Begin) {
            ctx.schedule(Tick(6), Pulse::End)?;
        }
        Ok(())
    }
}

#[test]
fn handles_address_only_their_original_system() {
    let log = RefCell::new(Vec::new());
    let timer = || Timer {
        fired: 0,
        log: &log,
        fail: false,
    };
    let mut a = System::new(vec![]).unwrap();
    let mut b = System::new(vec![]).unwrap();
    let handle = a.register_component("timer", timer()).unwrap();
    b.register_component("timer", timer()).unwrap();
    assert!(b.schedule_component(&handle, Tick(1), Pulse::End).is_err());
    a.schedule_component(&handle, Tick(1), Pulse::End).unwrap();
    let limit = RunLimits {
        events: 10,
        ticks: 2,
    };
    assert_eq!(a.run(limit).unwrap().events, 1);
    assert_eq!(b.run(limit).unwrap().events, 0);
}

#[test]
fn initialization_precedes_startup_and_events_share_the_global_budget() {
    for fail in [true, false] {
        let log = RefCell::default();
        let mut system = System::new(vec![]).unwrap();
        for name in ["z", "a"] {
            system
                .register_component(
                    name,
                    Timer {
                        fired: 0,
                        log: &log,
                        fail: fail && name == "z",
                    },
                )
                .unwrap();
        }
        let result = system.run(RunLimits {
            events: 5,
            ticks: 20,
        });
        let mut expected = vec![("init a", 0), ("init z", 0)];
        if fail {
            assert!(result.unwrap_err().contains("invalid timer"));
        } else {
            let run = result.unwrap();
            assert_eq!(run.layers["component/a"]["pulses"], 3);
            assert_eq!(run.layers["component/z"]["pulses"], 2);
            assert_eq!(
                (run.stop, run.events, run.tick),
                (StopReason::EventLimit, 5, 8)
            );
            expected.extend([
                ("start a", 0),
                ("start z", 0),
                ("begin a", 5),
                ("begin z", 5),
                ("end a", 6),
                ("end z", 6),
                ("end a", 8),
            ]);
        }
        assert_eq!(
            log.into_inner(),
            expected
                .into_iter()
                .map(|(s, t)| (s.to_owned(), t))
                .collect::<Vec<_>>()
        );
    }
}
