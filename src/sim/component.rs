use super::{Counters, Layers};
use crate::clock::Tick;
use std::any::Any;
use std::collections::{BTreeMap, btree_map::Entry};
use std::num::NonZeroU64;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DrainStatus {
    Unsupported,
    Pending,
    Drained,
}

pub trait Component {
    type Event: 'static;
    fn begin_drain(&mut self) {}
    fn end_drain(&mut self) {}
    fn drain_status(&self) -> DrainStatus {
        DrainStatus::Unsupported
    }
    fn save(&self) -> Result<serde_json::Value, String> {
        Err("component does not support checkpointing".into())
    }
    fn restore(&mut self, _state: serde_json::Value) -> Result<(), String> {
        Err("component does not support checkpointing".into())
    }

    fn counters(&self) -> Counters {
        Counters::new()
    }

    fn init(&mut self, _name: &str) -> Result<(), String> {
        Ok(())
    }
    fn startup(&mut self, ctx: &mut EventContext<Self::Event>) -> Result<(), String>;
    fn handle(
        &mut self,
        event: Self::Event,
        ctx: &mut EventContext<Self::Event>,
    ) -> Result<(), String>;
}

pub trait PrivateComponent {
    fn on_wake(&mut self, at: Tick) -> Result<Option<NonZeroU64>, String>;
}

pub(crate) struct Wakeup<C>(pub Tick, pub C);

impl<C: PrivateComponent> Component for Wakeup<C> {
    type Event = ();

    fn startup(&mut self, ctx: &mut EventContext<()>) -> Result<(), String> {
        ctx.schedule(self.0, ())
    }

    fn handle(&mut self, (): (), ctx: &mut EventContext<()>) -> Result<(), String> {
        if let Some(delay) = self.1.on_wake(ctx.now())? {
            let next = ctx
                .now()
                .0
                .checked_add(delay.get())
                .ok_or("private wake tick overflow")?;
            ctx.schedule(Tick(next), ())?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct ComponentId(usize);

pub struct ComponentHandle<E> {
    id: ComponentId,
    name: Arc<str>,
    event: std::marker::PhantomData<fn(E)>,
}

pub(crate) struct Delivery {
    destination: ComponentId,
    payload: Box<dyn Any>,
}

type Schedule<'a> = dyn FnMut(Tick, Delivery) -> Result<(), String> + 'a;

pub struct EventContext<'a, E> {
    name: &'a str,
    now: Tick,
    send: &'a mut dyn FnMut(Tick, E) -> Result<(), String>,
}

impl<E> EventContext<'_, E> {
    pub fn now(&self) -> Tick {
        self.now
    }
    pub fn name(&self) -> &str {
        self.name
    }
    pub fn schedule(&mut self, at: Tick, event: E) -> Result<(), String> {
        (self.send)(at, event)
    }
}

trait Handler {
    fn begin_drain(&mut self);
    fn end_drain(&mut self);
    fn drain_status(&self) -> DrainStatus;
    fn save(&self) -> Result<serde_json::Value, String>;
    fn restore(&mut self, state: serde_json::Value) -> Result<(), String>;
    fn counters(&self) -> Counters;
    fn init(&mut self, name: &str) -> Result<(), String>;
    fn dispatch(
        &mut self,
        name: &str,
        id: ComponentId,
        now: Tick,
        payload: Option<Box<dyn Any>>,
        schedule: &mut Schedule,
    ) -> Result<(), String>;
}

impl<C: Component> Handler for C {
    fn begin_drain(&mut self) {
        Component::begin_drain(self)
    }
    fn end_drain(&mut self) {
        Component::end_drain(self)
    }
    fn drain_status(&self) -> DrainStatus {
        Component::drain_status(self)
    }
    fn save(&self) -> Result<serde_json::Value, String> {
        Component::save(self)
    }
    fn restore(&mut self, state: serde_json::Value) -> Result<(), String> {
        Component::restore(self, state)
    }
    fn counters(&self) -> Counters {
        Component::counters(self)
    }

    fn init(&mut self, name: &str) -> Result<(), String> {
        Component::init(self, name)
    }
    fn dispatch(
        &mut self,
        name: &str,
        id: ComponentId,
        now: Tick,
        payload: Option<Box<dyn Any>>,
        schedule: &mut Schedule,
    ) -> Result<(), String> {
        let mut ctx = EventContext {
            name,
            now,
            send: &mut |at, event| {
                schedule(
                    at,
                    Delivery {
                        destination: id,
                        payload: Box::new(event),
                    },
                )
            },
        };
        match payload {
            None => self.startup(&mut ctx),
            Some(payload) => self.handle(
                *payload
                    .downcast::<C::Event>()
                    .map_err(|_| "component event type mismatch")?,
                &mut ctx,
            ),
        }
    }
}

#[derive(Default)]
pub(crate) struct Components<'a> {
    names: BTreeMap<Arc<str>, ComponentId>,
    models: Vec<(Arc<str>, Box<dyn Handler + 'a>)>,
}

impl<'a> Components<'a> {
    pub fn insert<C: Component + 'a>(
        &mut self,
        name: &str,
        model: C,
    ) -> Result<ComponentHandle<C::Event>, String> {
        if name.is_empty() {
            return Err("empty component name".into());
        }
        let Entry::Vacant(entry) = self.names.entry(Arc::from(name)) else {
            return Err(format!("duplicate private component {name}"));
        };
        let id = ComponentId(self.models.len());
        let name = entry.key().clone();
        self.models.push((entry.key().clone(), Box::new(model)));
        entry.insert(id);
        Ok(ComponentHandle {
            id,
            name,
            event: std::marker::PhantomData,
        })
    }

    pub fn address<E: 'static>(
        &self,
        handle: &ComponentHandle<E>,
        event: E,
    ) -> Result<Delivery, String> {
        if !self
            .models
            .get(handle.id.0)
            .is_some_and(|(name, _)| Arc::ptr_eq(name, &handle.name))
        {
            return Err("component handle belongs to a different system".into());
        }
        Ok(Delivery {
            destination: handle.id,
            payload: Box::new(event),
        })
    }

    pub fn snapshot(&self, layers: &mut Layers) {
        for (name, model) in &self.models {
            let counts = model.counters();
            if !counts.is_empty() {
                layers.insert(format!("component/{name}"), counts);
            }
        }
    }

    pub fn check_support(&self) -> Result<(), String> {
        for (name, model) in &self.models {
            if model.drain_status() == DrainStatus::Unsupported {
                return Err(format!("{name} does not support checkpointing"));
            }
        }
        Ok(())
    }

    pub fn drained(&self) -> bool {
        self.models
            .iter()
            .all(|(_, model)| model.drain_status() == DrainStatus::Drained)
    }

    pub fn begin_drain(&mut self) {
        for (_, model) in &mut self.models {
            model.begin_drain();
        }
    }

    pub fn end_drain(&mut self) {
        for (_, model) in &mut self.models {
            model.end_drain();
        }
    }

    pub fn save(&self) -> Result<BTreeMap<String, serde_json::Value>, String> {
        self.models
            .iter()
            .map(|(name, model)| {
                Ok((
                    name.to_string(),
                    model.save().map_err(|err| format!("{name}: {err}"))?,
                ))
            })
            .collect()
    }

    pub fn restore(&mut self, saved: BTreeMap<String, serde_json::Value>) -> Result<(), String> {
        if self
            .names
            .keys()
            .map(AsRef::as_ref)
            .ne(saved.keys().map(String::as_str))
        {
            return Err("checkpoint component names differ".into());
        }
        for (name, state) in saved {
            let id = self.names[name.as_str()];
            self.models[id.0]
                .1
                .restore(state)
                .map_err(|err| format!("{name}: {err}"))?;
        }
        if !self.drained() {
            return Err("restored component is not drained".into());
        }
        Ok(())
    }

    pub fn init(&mut self) -> Result<(), String> {
        for (name, id) in &self.names {
            self.models[id.0]
                .1
                .init(name)
                .map_err(|err| format!("{name}: {err}"))?;
        }
        Ok(())
    }

    pub fn start(
        &mut self,
        now: Tick,
        mut schedule: impl FnMut(Tick, Delivery) -> Result<(), String>,
    ) -> Result<(), String> {
        for (name, &id) in &self.names {
            self.models[id.0]
                .1
                .dispatch(name, id, now, None, &mut schedule)
                .map_err(|err| format!("{name}: {err}"))?;
        }
        Ok(())
    }

    pub fn deliver(
        &mut self,
        event: Delivery,
        now: Tick,
        mut schedule: impl FnMut(Tick, Delivery) -> Result<(), String>,
    ) -> Result<(), String> {
        let (name, model) = &mut self.models[event.destination.0];
        model
            .dispatch(
                name,
                event.destination,
                now,
                Some(event.payload),
                &mut schedule,
            )
            .map_err(|err| format!("{name}: {err}"))
    }
}
