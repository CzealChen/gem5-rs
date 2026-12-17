use super::config::{Bank, Config, PagePolicy, RankSlot, Row, Timing};
use super::power::PowerUsage;
use crate::clock::Tick;
use std::collections::{BTreeMap, VecDeque};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Command {
    Activate { bank: Bank, row: Row },
    Precharge { bank: Bank },
    PrechargeAll { rank: RankSlot },
    Read { bank: Bank, row: Row },
    Write { bank: Bank, row: Row },
    Refresh { rank: RankSlot },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CommandOutcome {
    Activated,
    Precharged,
    PrechargeAllDone(Tick),
    ReadReadyAt(Tick),
    WriteDataEnd(Tick),
    RefreshedUntil(Tick),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum Direction {
    Read,
    Write,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Burst {
    pub bank: Bank,
    pub row: Row,
    pub direction: Direction,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PreparedCommand {
    pub command: Command,
    pub issue_at: Tick,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BankPreparation {
    pub activate_at: Tick,
    pub column_at: Tick,
    pub hidden_prep: bool,
}

pub(crate) struct PreparedCommands<'a> {
    origin: &'a mut Device,
    commands: [Option<PreparedCommand>; 4],
    completion_at: Tick,
    state: Device,
}

impl PreparedCommands<'_> {
    pub(crate) fn commands(&self) -> impl DoubleEndedIterator<Item = PreparedCommand> + '_ {
        self.commands.iter().flatten().copied()
    }

    pub(crate) fn completion_at(&self) -> Tick {
        self.completion_at
    }

    pub(crate) fn commit(self) {
        let Self { origin, state, .. } = self;
        *origin = state;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TimingError {
    BankOutOfRange {
        bank: Bank,
    },
    RowOutOfRange {
        bank: Bank,
        row: Row,
    },
    BankClosed {
        bank: Bank,
    },
    BankOpen {
        bank: Bank,
        row: Row,
    },
    RowMismatch {
        bank: Bank,
        open: Row,
        requested: Row,
    },
    NotYetAllowed {
        earliest: Tick,
    },
    TickOverflow,
    AccessCountOverflow {
        bank: Bank,
    },
    CommandWindowTooSmall {
        slots: usize,
    },
}

fn checked_add(base: Tick, interval: Tick) -> Result<Tick, TimingError> {
    base.0
        .checked_add(interval.0)
        .map(Tick)
        .ok_or(TimingError::TickOverflow)
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
struct BankState {
    open_row: Option<Row>,
    act_allowed_at: Tick,
    pre_allowed_at: Tick,
    rd_allowed_at: Tick,
    wr_allowed_at: Tick,
    row_accesses: u64,
}

impl BankState {
    fn column_allowed_at(&self, direction: Direction) -> Tick {
        match direction {
            Direction::Read => self.rd_allowed_at,
            Direction::Write => self.wr_allowed_at,
        }
    }

    const CLOSED: Self = Self {
        open_row: None,
        act_allowed_at: Tick(0),
        pre_allowed_at: Tick(0),
        rd_allowed_at: Tick(0),
        wr_allowed_at: Tick(0),
        row_accesses: 0,
    };
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum PauseEvent {
    #[default]
    None,
    Pause,
    Resume,
}

#[derive(Clone, Copy, Default, serde::Serialize, serde::Deserialize)]
struct EnergyEvent {
    bank_delta: i32,
    pause: PauseEvent,
    activations: u32,
    precharges: u32,
    reads: u32,
    writes: u32,
    refreshes: u32,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct RankState {
    act_window: VecDeque<Tick>,
    refresh_ready_at: Tick,
    refresh_done_at: Tick,
    energy_events: BTreeMap<Tick, EnergyEvent>,
    active_banks: u32,
    energy_tick: Tick,
    active_ticks: u64,
    precharge_ticks: u64,
    energy_paused: bool,
}

impl RankState {
    fn new() -> Self {
        Self {
            act_window: VecDeque::new(),
            refresh_ready_at: Tick(0),
            refresh_done_at: Tick(0),
            energy_events: BTreeMap::new(),
            active_banks: 0,
            energy_tick: Tick(0),
            active_ticks: 0,
            precharge_ticks: 0,
            energy_paused: false,
        }
    }
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct Device {
    timing: Timing,
    bank_groups_per_rank: u32,
    channels: u32,
    ranks_per_channel: u32,
    banks_per_rank: u32,
    rows_per_bank: u64,
    commands_per_window: usize,
    page_policy: PagePolicy,
    max_accesses_per_row: u32,
    banks: Vec<BankState>,
    ranks: Vec<RankState>,
    command_windows: Vec<BTreeMap<Tick, usize>>,
    advanced_to: Tick,
    activations: u64,
    precharges: u64,
    reads: u64,
    writes: u64,
    refreshes: u64,
}

impl Device {
    pub(super) fn validate_checkpoint(&self, state: &Self) -> Result<(), String> {
        if self.timing != state.timing
            || self.bank_groups_per_rank != state.bank_groups_per_rank
            || self.channels != state.channels
            || self.ranks_per_channel != state.ranks_per_channel
            || self.banks_per_rank != state.banks_per_rank
            || self.rows_per_bank != state.rows_per_bank
            || self.commands_per_window != state.commands_per_window
            || self.page_policy != state.page_policy
            || self.max_accesses_per_row != state.max_accesses_per_row
            || self.banks.len() != state.banks.len()
            || state
                .banks
                .iter()
                .any(|b| b.open_row.is_some_and(|row| row.0 >= self.rows_per_bank))
            || state.ranks.len() != (self.ranks_per_channel * self.channels) as usize
            || state.ranks.iter().any(|rank| {
                rank.act_window.len() > self.timing.activation_limit as usize
                    || rank.active_banks > self.banks_per_rank
            })
            || state.command_windows.len() != self.channels as usize
            || state.command_windows.iter().any(|windows| {
                windows
                    .values()
                    .any(|&count| count > self.commands_per_window)
            })
        {
            return Err("invalid DRAM device checkpoint".into());
        }
        Ok(())
    }

    pub(crate) fn new(config: &Config) -> Self {
        let snapshot = config.snapshot();
        let commands_per_window = snapshot.timing.commands_per_window() as usize;
        Self {
            timing: snapshot.timing,
            bank_groups_per_rank: snapshot.geometry.bank_groups_per_rank,
            channels: snapshot.geometry.channels,
            ranks_per_channel: snapshot.geometry.ranks_per_channel,
            banks_per_rank: snapshot.geometry.banks_per_rank,
            rows_per_bank: snapshot.geometry.rows_per_bank,
            commands_per_window,
            page_policy: snapshot.page_policy,
            max_accesses_per_row: snapshot.max_accesses_per_row,
            banks: vec![
                BankState::CLOSED;
                (snapshot.geometry.banks_per_rank
                    * snapshot.geometry.ranks_per_channel
                    * snapshot.geometry.channels) as usize
            ],
            ranks: vec![
                RankState::new();
                (snapshot.geometry.ranks_per_channel * snapshot.geometry.channels) as usize
            ],
            command_windows: vec![BTreeMap::new(); snapshot.geometry.channels as usize],
            advanced_to: Tick(0),
            activations: 0,
            precharges: 0,
            reads: 0,
            writes: 0,
            refreshes: 0,
        }
    }

    pub(crate) fn advance(&mut self, now: Tick) {
        self.advanced_to = Tick(self.advanced_to.0.max(now.0));
        let window = self.timing.command_window.0;
        for windows in &mut self.command_windows {
            windows.retain(|start, _| match start.0.checked_add(window) {
                Some(end) => end > now.0,
                None => true,
            });
        }
        self.advance_energy(now);
    }

    fn advance_energy(&mut self, now: Tick) {
        for rank in &mut self.ranks {
            while let Some((&tick, event)) = rank.energy_events.first_key_value() {
                if tick.0 > now.0 {
                    break;
                }
                let event = *event;
                rank.energy_events.pop_first();
                if tick.0 > rank.energy_tick.0 {
                    let duration = tick.0 - rank.energy_tick.0;
                    if !rank.energy_paused {
                        if rank.active_banks > 0 {
                            rank.active_ticks = rank.active_ticks.saturating_add(duration);
                        } else {
                            rank.precharge_ticks = rank.precharge_ticks.saturating_add(duration);
                        }
                    }
                    rank.energy_tick = tick;
                }
                let active = i64::from(rank.active_banks) + i64::from(event.bank_delta);
                rank.active_banks =
                    u32::try_from(active).expect("DRAM active bank count underflow");
                self.activations = self
                    .activations
                    .saturating_add(u64::from(event.activations));
                self.precharges = self.precharges.saturating_add(u64::from(event.precharges));
                self.reads = self.reads.saturating_add(u64::from(event.reads));
                self.writes = self.writes.saturating_add(u64::from(event.writes));
                self.refreshes = self.refreshes.saturating_add(u64::from(event.refreshes));
                match event.pause {
                    PauseEvent::None => {}
                    PauseEvent::Pause => rank.energy_paused = true,
                    PauseEvent::Resume => rank.energy_paused = false,
                }
            }
            if now.0 > rank.energy_tick.0 {
                let duration = now.0 - rank.energy_tick.0;
                if !rank.energy_paused {
                    if rank.active_banks > 0 {
                        rank.active_ticks = rank.active_ticks.saturating_add(duration);
                    } else {
                        rank.precharge_ticks = rank.precharge_ticks.saturating_add(duration);
                    }
                }
                rank.energy_tick = now;
            }
        }
    }

    pub(crate) fn row_hit_at(&self, burst: Burst) -> Result<Option<Tick>, TimingError> {
        let Burst {
            bank,
            row,
            direction,
        } = burst;
        if row.0 >= self.rows_per_bank {
            return Err(TimingError::RowOutOfRange { bank, row });
        }
        let state = self.bank(bank)?;
        Ok((state.open_row == Some(row)).then_some(state.column_allowed_at(direction)))
    }

    pub(crate) fn bank_count(&self) -> usize {
        self.banks.len()
    }

    pub(crate) fn rank_of(&self, bank: Bank) -> RankSlot {
        RankSlot(bank.0 / self.banks_per_rank)
    }

    pub(crate) fn channel_of_rank(&self, rank: RankSlot) -> usize {
        (rank.0 / self.ranks_per_channel) as usize
    }

    pub(crate) fn channel_of_bank(&self, bank: Bank) -> usize {
        self.channel_of_rank(self.rank_of(bank))
    }

    fn command_channel(&self, command: Command) -> usize {
        match command {
            Command::Activate { bank, .. }
            | Command::Precharge { bank }
            | Command::Read { bank, .. }
            | Command::Write { bank, .. } => self.channel_of_bank(bank),
            Command::PrechargeAll { rank } | Command::Refresh { rank } => {
                self.channel_of_rank(rank)
            }
        }
    }

    pub(crate) fn start_energy(&mut self, tick: Tick) {
        for rank in &mut self.ranks {
            rank.energy_tick = tick;
        }
    }

    pub(crate) fn pause_energy_rank(&mut self, rank: RankSlot, tick: Tick) {
        self.record_power_event(rank.index(), tick, PauseEvent::Pause);
    }

    pub(crate) fn resume_energy_rank(&mut self, rank: RankSlot, tick: Tick) {
        self.record_power_event(rank.index(), tick, PauseEvent::Resume);
    }

    pub(crate) fn power_usage(&self) -> PowerUsage {
        PowerUsage {
            activations: self.activations,
            precharges: self.precharges,
            active_ticks: self
                .ranks
                .iter()
                .map(|rank| rank.active_ticks)
                .fold(0, u64::saturating_add),
            precharge_ticks: self
                .ranks
                .iter()
                .map(|rank| rank.precharge_ticks)
                .fold(0, u64::saturating_add),
            reads: self.reads,
            writes: self.writes,
            refreshes: self.refreshes,
        }
    }

    fn record_activation(&mut self, rank: usize, tick: Tick) {
        let event = self.ranks[rank].energy_events.entry(tick).or_default();
        event.bank_delta += 1;
        event.activations += 1;
    }

    fn record_precharge(&mut self, rank: usize, tick: Tick, count: u32) {
        let event = self.ranks[rank].energy_events.entry(tick).or_default();
        event.bank_delta -= i32::try_from(count).unwrap_or(i32::MAX);
        event.precharges = event.precharges.saturating_add(count);
    }

    fn record_read(&mut self, rank: usize, tick: Tick) {
        self.ranks[rank]
            .energy_events
            .entry(tick)
            .or_default()
            .reads += 1;
    }

    fn record_write(&mut self, rank: usize, tick: Tick) {
        self.ranks[rank]
            .energy_events
            .entry(tick)
            .or_default()
            .writes += 1;
    }

    fn record_refresh(&mut self, rank: usize, tick: Tick) {
        self.ranks[rank]
            .energy_events
            .entry(tick)
            .or_default()
            .refreshes += 1;
    }

    fn record_power_event(&mut self, rank: usize, tick: Tick, pause: PauseEvent) {
        self.ranks[rank]
            .energy_events
            .entry(tick)
            .or_default()
            .pause = pause;
    }

    pub(crate) fn auto_precharge_after(
        &self,
        burst: Burst,
        got_more_hits: bool,
        got_bank_conflict: bool,
    ) -> Result<bool, TimingError> {
        let state = self.bank(burst.bank)?;
        let next_accesses = state
            .row_accesses
            .checked_add(1)
            .ok_or(TimingError::AccessCountOverflow { bank: burst.bank })?;
        let policy = match self.page_policy {
            PagePolicy::Open => false,
            PagePolicy::OpenAdaptive => !got_more_hits && got_bank_conflict,
            PagePolicy::Close => true,
            PagePolicy::CloseAdaptive => !got_more_hits,
        };
        let limit_reached =
            self.max_accesses_per_row != 0 && next_accesses == u64::from(self.max_accesses_per_row);
        Ok(policy || limit_reached)
    }

    pub(crate) fn bank_preparation(
        &self,
        burst: Burst,
        now: Tick,
        min_column: Tick,
    ) -> Result<BankPreparation, TimingError> {
        let state = self.bank(burst.bank)?;
        let t_rcd = match burst.direction {
            Direction::Read => self.timing.t_rcd,
            Direction::Write => self.timing.t_rcd_wr,
        };
        let activate_at = match state.open_row {
            None => state.act_allowed_at.max(now),
            Some(_) => checked_add(state.pre_allowed_at.max(now), self.timing.t_rp)?,
        };
        let prepared_at = checked_add(activate_at, t_rcd)?;
        Ok(BankPreparation {
            activate_at,
            column_at: state.column_allowed_at(burst.direction).max(prepared_at),
            hidden_prep: activate_at <= now || prepared_at <= min_column,
        })
    }

    #[cfg(test)]
    pub(crate) fn prepare_burst(
        &mut self,
        burst: Burst,
        now: Tick,
        min_column: Tick,
    ) -> Result<PreparedCommands<'_>, TimingError> {
        self.prepare_burst_with(burst, now, min_column, false)
    }

    pub(crate) fn prepare_burst_with(
        &mut self,
        burst: Burst,
        now: Tick,
        min_column: Tick,
        auto_precharge: bool,
    ) -> Result<PreparedCommands<'_>, TimingError> {
        let mut preview = self.clone();
        preview.advance(now);
        let mut commands: [Option<PreparedCommand>; 4] = [None; 4];
        let mut next = 0;

        if let Some(open) = preview.bank(burst.bank)?.open_row
            && open != burst.row
        {
            let command = Command::Precharge { bank: burst.bank };
            let issue_at = preview.earliest(command, now)?;
            preview.commit(command, issue_at)?;
            commands[next] = Some(PreparedCommand { command, issue_at });
            next += 1;
        }

        if preview.bank(burst.bank)?.open_row.is_none() {
            let command = Command::Activate {
                bank: burst.bank,
                row: burst.row,
            };
            let issue_at = preview.earliest(command, now)?;
            preview.commit(command, issue_at)?;
            commands[next] = Some(PreparedCommand { command, issue_at });
            next += 1;
        }

        let command = match burst.direction {
            Direction::Read => Command::Read {
                bank: burst.bank,
                row: burst.row,
            },
            Direction::Write => Command::Write {
                bank: burst.bank,
                row: burst.row,
            },
        };
        let issue_at = preview.earliest(command, min_column)?;
        let completion_at = match preview.commit(command, issue_at)? {
            CommandOutcome::ReadReadyAt(tick) | CommandOutcome::WriteDataEnd(tick) => tick,
            _ => unreachable!(),
        };
        commands[next] = Some(PreparedCommand { command, issue_at });
        if auto_precharge {
            let state = preview.bank(burst.bank)?;
            let precharge_at = state.pre_allowed_at.max(now);
            let precharge_done_at = checked_add(precharge_at, preview.timing.t_rp)?;
            let state = preview.bank_mut(burst.bank)?;
            state.open_row = None;
            state.act_allowed_at = Tick(state.act_allowed_at.0.max(precharge_done_at.0));
            state.pre_allowed_at = Tick(state.pre_allowed_at.0.max(precharge_at.0));
            let rank = preview.rank_of(burst.bank);
            preview.ranks[rank.index()].refresh_ready_at = Tick(
                preview.ranks[rank.index()]
                    .refresh_ready_at
                    .0
                    .max(precharge_done_at.0),
            );
            preview.record_precharge(rank.index(), precharge_at, 1);
            commands[next + 1] = Some(PreparedCommand {
                command: Command::Precharge { bank: burst.bank },
                issue_at: precharge_at,
            });
        }

        Ok(PreparedCommands {
            origin: self,
            commands,
            completion_at,
            state: preview,
        })
    }

    pub(crate) fn prepare_refresh_rank(
        &mut self,
        now: Tick,
        rank: RankSlot,
    ) -> Result<PreparedCommands<'_>, TimingError> {
        let precharge_all = Command::PrechargeAll { rank };
        let refresh = Command::Refresh { rank };
        let mut preview = self.clone();
        preview.advance(now);
        let mut commands: [Option<PreparedCommand>; 4] = [None; 4];
        let mut next = 0;

        let refresh_at = match preview.earliest(refresh, now) {
            Ok(at) => at,
            Err(TimingError::BankOpen { .. }) => {
                let precharge_at = preview.earliest(precharge_all, now)?;
                let precharge_done_at = match preview.commit(precharge_all, precharge_at)? {
                    CommandOutcome::PrechargeAllDone(at) => at,
                    _ => unreachable!(),
                };
                commands[next] = Some(PreparedCommand {
                    command: precharge_all,
                    issue_at: precharge_at,
                });
                next += 1;
                preview.earliest(refresh, precharge_done_at)?
            }
            Err(error) => return Err(error),
        };

        let completion_at = match preview.commit(refresh, refresh_at)? {
            CommandOutcome::RefreshedUntil(at) => at,
            _ => unreachable!(),
        };
        commands[next] = Some(PreparedCommand {
            command: refresh,
            issue_at: refresh_at,
        });

        Ok(PreparedCommands {
            origin: self,
            commands,
            completion_at,
            state: preview,
        })
    }

    fn bank(&self, bank: Bank) -> Result<&BankState, TimingError> {
        self.banks
            .get(bank.0 as usize)
            .ok_or(TimingError::BankOutOfRange { bank })
    }

    fn bank_mut(&mut self, bank: Bank) -> Result<&mut BankState, TimingError> {
        self.banks
            .get_mut(bank.0 as usize)
            .ok_or(TimingError::BankOutOfRange { bank })
    }

    fn open_bank(&self, bank: Bank, row: Row) -> Result<&BankState, TimingError> {
        let state = self.bank(bank)?;
        match state.open_row {
            None => Err(TimingError::BankClosed { bank }),
            Some(open) if open != row => Err(TimingError::RowMismatch {
                bank,
                open,
                requested: row,
            }),
            Some(_) => Ok(state),
        }
    }

    fn rank_banks(&self, rank: RankSlot) -> Result<std::ops::Range<usize>, TimingError> {
        let start = rank.index() * self.banks_per_rank as usize;
        let end = start + self.banks_per_rank as usize;
        if end > self.banks.len() {
            return Err(TimingError::BankOutOfRange {
                bank: Bank(rank.0 * self.banks_per_rank),
            });
        }
        Ok(start..end)
    }

    pub(crate) fn rank_has_open_bank(&self, rank: RankSlot) -> Result<bool, TimingError> {
        let banks = self.rank_banks(rank)?;
        Ok(self.banks[banks]
            .iter()
            .any(|state| state.open_row.is_some()))
    }

    pub(crate) fn wake_rank(
        &mut self,
        rank: RankSlot,
        tick: Tick,
        delay: Tick,
    ) -> Result<Tick, TimingError> {
        let banks = self.rank_banks(rank)?;
        let ready = checked_add(tick, delay)?;
        for state in &mut self.banks[banks] {
            state.act_allowed_at = Tick(state.act_allowed_at.0.max(ready.0));
            state.pre_allowed_at = Tick(state.pre_allowed_at.0.max(ready.0));
            state.rd_allowed_at = Tick(state.rd_allowed_at.0.max(ready.0));
            state.wr_allowed_at = Tick(state.wr_allowed_at.0.max(ready.0));
        }
        self.ranks[rank.index()].refresh_ready_at =
            Tick(self.ranks[rank.index()].refresh_ready_at.0.max(ready.0));
        self.ranks[rank.index()].refresh_done_at =
            Tick(self.ranks[rank.index()].refresh_done_at.0.max(ready.0));
        Ok(ready)
    }

    fn precharge_all_floor(&self, rank: RankSlot) -> Result<Tick, TimingError> {
        let banks = self.rank_banks(rank)?;
        let mut legal = self.ranks[rank.index()].refresh_done_at;
        for state in &self.banks[banks] {
            legal = Tick(legal.0.max(state.pre_allowed_at.0));
        }
        Ok(legal)
    }

    fn refresh_floor(&self, rank: RankSlot) -> Result<Tick, TimingError> {
        let banks = self.rank_banks(rank)?;
        for (offset, state) in self.banks[banks.clone()].iter().enumerate() {
            if let Some(row) = state.open_row {
                return Err(TimingError::BankOpen {
                    bank: Bank(banks.start as u32 + offset as u32),
                    row,
                });
            }
        }
        Ok(Tick(
            self.ranks[rank.index()]
                .refresh_ready_at
                .0
                .max(self.ranks[rank.index()].refresh_done_at.0),
        ))
    }

    fn commit_precharge_all(
        &mut self,
        tick: Tick,
        rank: RankSlot,
    ) -> Result<CommandOutcome, TimingError> {
        let banks = self.rank_banks(rank)?;
        let pre_done_at = checked_add(tick, self.timing.t_rp)?;
        let closed = self.banks[banks.clone()]
            .iter()
            .filter(|state| state.open_row.is_some())
            .count();
        for state in &mut self.banks[banks] {
            state.open_row = None;
            state.act_allowed_at = Tick(state.act_allowed_at.0.max(pre_done_at.0));
            state.pre_allowed_at = Tick(state.pre_allowed_at.0.max(tick.0));
        }
        self.ranks[rank.index()].refresh_ready_at = Tick(
            self.ranks[rank.index()]
                .refresh_ready_at
                .0
                .max(pre_done_at.0),
        );
        if closed > 0 {
            self.record_precharge(rank.index(), tick, closed as u32);
        }
        Ok(CommandOutcome::PrechargeAllDone(pre_done_at))
    }

    fn commit_refresh(
        &mut self,
        tick: Tick,
        rank: RankSlot,
    ) -> Result<CommandOutcome, TimingError> {
        let ref_done_at = checked_add(tick, self.timing.t_rfc)?;
        self.ranks[rank.index()].refresh_done_at = Tick(
            self.ranks[rank.index()]
                .refresh_done_at
                .0
                .max(ref_done_at.0),
        );
        self.record_refresh(rank.index(), tick);
        Ok(CommandOutcome::RefreshedUntil(ref_done_at))
    }

    fn window_start(&self, tick: Tick) -> Tick {
        let window = self.timing.command_window.0;
        Tick(tick.0 - tick.0 % window)
    }

    fn window_earliest(&self, from: Tick, channel: usize) -> Result<Tick, TimingError> {
        let mut tick = from;
        loop {
            let start = self.window_start(tick);
            let used = self.command_windows[channel]
                .get(&start)
                .copied()
                .unwrap_or(0);
            if used < self.commands_per_window {
                return Ok(tick);
            }
            tick = checked_add(start, self.timing.command_window)?;
        }
    }

    fn multi_window_plan(
        &self,
        tick: Tick,
        max_split: Tick,
        channel: usize,
    ) -> Result<(Tick, Tick, Tick), TimingError> {
        let slots = self.commands_per_window;
        if slots < 2 {
            return Err(TimingError::CommandWindowTooSmall { slots });
        }
        let window = self.timing.command_window;
        let mut cmd_at = tick;
        let mut burst_tick = self.window_start(tick);
        let mut burst_offset = Tick(0);
        let first_cmd_offset = tick.0 % window.0;
        while max_split.0 > first_cmd_offset.saturating_add(burst_offset.0) {
            burst_offset = checked_add(burst_offset, window)?;
        }
        let mut first_cmd_tick = Tick(
            burst_tick
                .0
                .saturating_sub(burst_offset.0.min(burst_tick.0)),
        );
        loop {
            let same_burst = burst_tick == first_cmd_tick;
            let first_count = self.command_windows[channel]
                .get(&first_cmd_tick)
                .copied()
                .unwrap_or(0);
            let second_count = if same_burst {
                first_count + 1
            } else {
                self.command_windows[channel]
                    .get(&burst_tick)
                    .copied()
                    .unwrap_or(0)
            };
            let first_can_issue = first_count < slots;
            let second_can_issue = second_count < slots;
            if !second_can_issue {
                burst_tick = checked_add(burst_tick, window)?;
                cmd_at = burst_tick;
            }
            let gap_violated = !same_burst
                && burst_tick.0 > first_cmd_tick.0
                && burst_tick.0 - first_cmd_tick.0 > max_split.0;
            if !first_can_issue || (!second_can_issue && gap_violated) {
                first_cmd_tick = checked_add(first_cmd_tick, window)?;
            }
            if first_can_issue && second_can_issue {
                return Ok((cmd_at, first_cmd_tick, burst_tick));
            }
        }
    }

    fn apply_column(&mut self, bank: Bank, is_read: bool, tick: Tick) -> Result<(), TimingError> {
        let timing = self.timing;
        let wr_to_rd_same = checked_add(
            checked_add(timing.t_cwl, timing.t_burst_max)?,
            timing.t_wtr_l,
        )?;
        let rd_to_wr_same = checked_add(timing.t_rtw, timing.t_burst_max)?;
        let write_to_read = checked_add(checked_add(timing.t_burst, timing.t_wtr)?, timing.t_cwl)?;
        let read_to_write = checked_add(timing.t_burst, timing.t_rtw)?;
        let (same_rd, same_wr, diff_rd, diff_wr) = if is_read {
            (
                timing.t_ccd_l,
                Tick(timing.t_ccd_l.0.max(rd_to_wr_same.0)),
                timing.t_burst_min,
                read_to_write,
            )
        } else {
            (
                Tick(timing.t_ccd_l.0.max(wr_to_rd_same.0)),
                timing.t_ccd_l_wr,
                write_to_read,
                timing.t_burst_min,
            )
        };
        let same_rd_at = checked_add(tick, same_rd)?;
        let same_wr_at = checked_add(tick, same_wr)?;
        let diff_rd_at = checked_add(tick, diff_rd)?;
        let diff_wr_at = checked_add(tick, diff_wr)?;
        let rank_to_rank = checked_add(timing.t_burst, timing.t_cs)?;
        let rank_to_rank_at = checked_add(tick, rank_to_rank)?;

        let groups = self.bank_groups_per_rank;
        let rank = self.rank_of(bank);
        let channel = self.channel_of_bank(bank);
        let ranks_per_channel = self.ranks_per_channel;
        let local_bank = bank.0 % self.banks_per_rank;
        let accessed_group = if groups == 0 {
            local_bank
        } else {
            local_bank % groups
        };
        for (index, state) in self.banks.iter_mut().enumerate() {
            let index_rank = index / self.banks_per_rank as usize;
            if (index_rank as u32 / ranks_per_channel) as usize != channel {
                continue;
            }
            let (rd_at, wr_at) = if index_rank != rank.index() {
                (rank_to_rank_at, rank_to_rank_at)
            } else if groups != 0 && (index as u32 % self.banks_per_rank) % groups == accessed_group
            {
                (same_rd_at, same_wr_at)
            } else {
                (diff_rd_at, diff_wr_at)
            };
            state.rd_allowed_at = Tick(state.rd_allowed_at.0.max(rd_at.0));
            state.wr_allowed_at = Tick(state.wr_allowed_at.0.max(wr_at.0));
        }
        Ok(())
    }

    pub(crate) fn earliest(&self, command: Command, not_before: Tick) -> Result<Tick, TimingError> {
        let legal = match command {
            Command::Activate { bank, row } => {
                let state = self.bank(bank)?;
                if row.0 >= self.rows_per_bank {
                    return Err(TimingError::RowOutOfRange { bank, row });
                }
                match state.open_row {
                    Some(open) => return Err(TimingError::BankOpen { bank, row: open }),
                    None => Tick(
                        state
                            .act_allowed_at
                            .0
                            .max(self.ranks[self.rank_of(bank).index()].refresh_done_at.0),
                    ),
                }
            }
            Command::Precharge { bank } => {
                let state = self.bank(bank)?;
                if state.open_row.is_none() {
                    return Err(TimingError::BankClosed { bank });
                }
                state.pre_allowed_at
            }
            Command::PrechargeAll { rank } => self.precharge_all_floor(rank)?,
            Command::Read { bank, row } => self.open_bank(bank, row)?.rd_allowed_at,
            Command::Write { bank, row } => self.open_bank(bank, row)?.wr_allowed_at,
            Command::Refresh { rank } => self.refresh_floor(rank)?,
        };
        let floor = Tick(legal.0.max(not_before.0).max(self.advanced_to.0));
        let channel = self.command_channel(command);
        if matches!(
            command,
            Command::PrechargeAll { .. } | Command::Refresh { .. }
        ) {
            Ok(floor)
        } else if matches!(command, Command::Activate { .. }) && self.timing.two_cycle_activate {
            self.multi_window_plan(floor, self.timing.t_aad, channel)
                .map(|(cmd_at, _, _)| cmd_at)
        } else {
            self.window_earliest(floor, channel)
        }
    }

    pub(crate) fn commit(
        &mut self,
        command: Command,
        tick: Tick,
    ) -> Result<CommandOutcome, TimingError> {
        let earliest = self.earliest(command, tick)?;
        if tick < earliest {
            return Err(TimingError::NotYetAllowed { earliest });
        }
        let multi_window =
            if matches!(command, Command::Activate { .. }) && self.timing.two_cycle_activate {
                let channel = self.command_channel(command);
                let plan = self.multi_window_plan(tick, self.timing.t_aad, channel)?;
                if plan.0 != tick {
                    return Err(TimingError::NotYetAllowed { earliest: plan.0 });
                }
                Some(plan)
            } else {
                None
            };
        let outcome = match command {
            Command::Activate { bank, row } => {
                let pre_allowed_at = checked_add(tick, self.timing.t_ras)?;
                let rd_allowed_at = checked_add(tick, self.timing.t_rcd)?;
                let wr_allowed_at = checked_add(tick, self.timing.t_rcd_wr)?;
                let act_diff_group = checked_add(tick, self.timing.t_rrd)?;
                let act_same_group = checked_add(tick, self.timing.t_rrd_l)?;

                let rank = self.rank_of(bank);
                let bank_range = self.rank_banks(rank)?;
                let limit = self.timing.activation_limit as usize;
                let xaw_allowed_at = {
                    let window = &mut self.ranks[rank.index()].act_window;
                    let len = window.len();
                    let (post_len, post_oldest) = if limit == 0 {
                        (0, None)
                    } else if len < limit {
                        (len + 1, Some(window.front().copied().unwrap_or(tick)))
                    } else if limit >= 2 {
                        (limit, window.get(1).copied())
                    } else {
                        (1, Some(tick))
                    };
                    let xaw_allowed_at = if post_len == limit && limit > 0 {
                        post_oldest
                            .filter(|oldest| oldest.0 != 0)
                            .map(|oldest| checked_add(oldest, self.timing.t_xaw))
                            .transpose()?
                    } else {
                        None
                    };
                    if limit > 0 {
                        window.push_back(tick);
                        while window.len() > limit {
                            window.pop_front();
                        }
                    }
                    xaw_allowed_at
                };

                let groups = self.bank_groups_per_rank;
                let local_bank = bank.0 % self.banks_per_rank;
                let accessed_group = if groups == 0 {
                    local_bank
                } else {
                    local_bank % groups
                };
                let state = self.bank_mut(bank)?;
                state.open_row = Some(row);
                state.row_accesses = 0;
                state.pre_allowed_at = Tick(state.pre_allowed_at.0.max(pre_allowed_at.0));
                state.rd_allowed_at = Tick(state.rd_allowed_at.0.max(rd_allowed_at.0));
                state.wr_allowed_at = Tick(state.wr_allowed_at.0.max(wr_allowed_at.0));

                for (index, state) in self.banks.iter_mut().enumerate() {
                    if !bank_range.contains(&index) {
                        continue;
                    }
                    let local_index = (index - bank_range.start) as u32;
                    let same_group = groups != 0 && local_index % groups == accessed_group;
                    let allowed_at = if same_group {
                        act_same_group
                    } else {
                        act_diff_group
                    };
                    let mut allowed = state.act_allowed_at.0.max(allowed_at.0);
                    if let Some(xaw) = xaw_allowed_at {
                        allowed = allowed.max(xaw.0);
                    }
                    state.act_allowed_at = Tick(allowed);
                }
                self.record_activation(rank.index(), tick);
                CommandOutcome::Activated
            }
            Command::Precharge { bank } => {
                let act_allowed_at = checked_add(tick, self.timing.t_rp)?;
                let pre_allowed_at = checked_add(tick, self.timing.t_ppd)?;
                let rank = self.rank_of(bank);
                let bank_range = self.rank_banks(rank)?;
                for state in &mut self.banks[bank_range] {
                    state.pre_allowed_at = Tick(state.pre_allowed_at.0.max(pre_allowed_at.0));
                }
                let state = self.bank_mut(bank)?;
                state.open_row = None;
                state.act_allowed_at = Tick(state.act_allowed_at.0.max(act_allowed_at.0));
                self.ranks[rank.index()].refresh_ready_at = Tick(
                    self.ranks[rank.index()]
                        .refresh_ready_at
                        .0
                        .max(act_allowed_at.0),
                );
                self.record_precharge(rank.index(), tick, 1);
                CommandOutcome::Precharged
            }
            Command::PrechargeAll { rank } => self.commit_precharge_all(tick, rank)?,
            Command::Read { bank, .. } => {
                let row_accesses = self
                    .bank(bank)?
                    .row_accesses
                    .checked_add(1)
                    .ok_or(TimingError::AccessCountOverflow { bank })?;
                let data_end =
                    checked_add(checked_add(tick, self.timing.t_cl)?, self.timing.t_burst)?;
                let pre_allowed_at = checked_add(tick, self.timing.t_rtp)?;
                self.apply_column(bank, true, tick)?;
                let state = self.bank_mut(bank)?;
                state.row_accesses = row_accesses;
                state.pre_allowed_at = Tick(state.pre_allowed_at.0.max(pre_allowed_at.0));
                let rank = self.rank_of(bank);
                self.ranks[rank.index()].refresh_ready_at =
                    Tick(self.ranks[rank.index()].refresh_ready_at.0.max(data_end.0));
                self.record_read(rank.index(), tick);
                CommandOutcome::ReadReadyAt(data_end)
            }
            Command::Write { bank, .. } => {
                let row_accesses = self
                    .bank(bank)?
                    .row_accesses
                    .checked_add(1)
                    .ok_or(TimingError::AccessCountOverflow { bank })?;
                let data_end =
                    checked_add(checked_add(tick, self.timing.t_cwl)?, self.timing.t_burst)?;
                let pre_allowed_at = checked_add(data_end, self.timing.t_wr)?;
                self.apply_column(bank, false, tick)?;
                let state = self.bank_mut(bank)?;
                state.row_accesses = row_accesses;
                state.pre_allowed_at = Tick(state.pre_allowed_at.0.max(pre_allowed_at.0));
                let rank = self.rank_of(bank);
                self.ranks[rank.index()].refresh_ready_at =
                    Tick(self.ranks[rank.index()].refresh_ready_at.0.max(data_end.0));
                self.record_write(rank.index(), tick);
                CommandOutcome::WriteDataEnd(data_end)
            }
            Command::Refresh { rank } => self.commit_refresh(tick, rank)?,
        };
        if !matches!(
            command,
            Command::PrechargeAll { .. } | Command::Refresh { .. }
        ) {
            if let Some((_, first_cmd_tick, burst_tick)) = multi_window {
                for start in [first_cmd_tick, burst_tick] {
                    let channel = self.command_channel(command);
                    *self.command_windows[channel].entry(start).or_insert(0) += 1;
                }
            } else {
                let start = self.window_start(tick);
                let channel = self.command_channel(command);
                *self.command_windows[channel].entry(start).or_insert(0) += 1;
            }
        }
        Ok(outcome)
    }
}

#[cfg(test)]
mod tests;
