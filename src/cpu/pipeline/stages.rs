use super::*;

pub(super) type Execute = (u64, Prediction, Result<Decoded, Fault>);

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct Latch<T> {
    current: T,
    #[serde(skip)]
    next: T,
}

impl<T: Default> Default for Latch<T> {
    fn default() -> Self {
        Self {
            current: T::default(),
            next: T::default(),
        }
    }
}

impl<T: Default> Latch<T> {
    pub(super) fn current(&self) -> &T {
        &self.current
    }
    pub(super) fn current_mut(&mut self) -> &mut T {
        &mut self.current
    }
    pub(super) fn take_current(&mut self) -> T {
        std::mem::take(&mut self.current)
    }
    fn write_next(&mut self, value: T) {
        self.next = value;
    }
    fn commit(&mut self) {
        self.current = std::mem::take(&mut self.next);
    }
}

pub(super) struct StageSnapshot {
    pub(super) decode: Option<Fetch>,
    pub(super) execute: Option<Execute>,
    pub(super) memory: Option<Mem>,
    pub(super) wb: Option<ResultSlot>,
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
pub(super) struct Stages {
    pub(super) decode: Latch<Option<Fetch>>,
    pub(super) execute: Latch<Option<Execute>>,
    pub(super) memory: Latch<Option<Mem>>,
    pub(super) wb: Latch<Option<ResultSlot>>,
}

impl Stages {
    pub(super) fn take_current(&mut self) -> StageSnapshot {
        StageSnapshot {
            decode: self.decode.take_current(),
            execute: self.execute.take_current(),
            memory: self.memory.take_current(),
            wb: self.wb.take_current(),
        }
    }
    pub(super) fn commit(&mut self, next: StageSnapshot) {
        self.decode.write_next(next.decode);
        self.execute.write_next(next.execute);
        self.memory.write_next(next.memory);
        self.wb.write_next(next.wb);
        self.decode.commit();
        self.execute.commit();
        self.memory.commit();
        self.wb.commit();
    }
}
