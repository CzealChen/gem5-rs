use super::config::{Bank, Config, PagePolicy, Row, Timing};
use crate::clock::Tick;
use std::collections::{BTreeMap, VecDeque};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Command {
    Activate { bank: Bank, row: Row },
    Precharge { bank: Bank },
    PrechargeAll,
    Read { bank: Bank, row: Row },
    Write { bank: Bank, row: Row },
    Refresh,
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

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct Device {
    timing: Timing,
    bank_groups_per_rank: u32,
    rows_per_bank: u64,
    commands_per_window: usize,
    page_policy: PagePolicy,
    max_accesses_per_row: u32,
    banks: Vec<BankState>,
    act_window: VecDeque<Tick>,
    command_windows: BTreeMap<Tick, usize>,
    advanced_to: Tick,
    refresh_ready_at: Tick,
    refresh_done_at: Tick,
}

impl Device {
    pub(super) fn validate_checkpoint(&self, state: &Self) -> Result<(), String> {
        if self.timing != state.timing
            || self.bank_groups_per_rank != state.bank_groups_per_rank
            || self.rows_per_bank != state.rows_per_bank
            || self.commands_per_window != state.commands_per_window
            || self.page_policy != state.page_policy
            || self.max_accesses_per_row != state.max_accesses_per_row
            || self.banks.len() != state.banks.len()
            || state
                .banks
                .iter()
                .any(|b| b.open_row.is_some_and(|row| row.0 >= self.rows_per_bank))
            || state.act_window.len() > self.timing.activation_limit as usize
            || state
                .command_windows
                .values()
                .any(|&count| count > self.commands_per_window)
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
            rows_per_bank: snapshot.geometry.rows_per_bank,
            commands_per_window,
            page_policy: snapshot.page_policy,
            max_accesses_per_row: snapshot.max_accesses_per_row,
            banks: vec![BankState::CLOSED; snapshot.geometry.banks_per_rank as usize],
            act_window: VecDeque::new(),
            command_windows: BTreeMap::new(),
            advanced_to: Tick(0),
            refresh_ready_at: Tick(0),
            refresh_done_at: Tick(0),
        }
    }

    pub(crate) fn advance(&mut self, now: Tick) {
        self.advanced_to = Tick(self.advanced_to.0.max(now.0));
        let window = self.timing.command_window.0;
        self.command_windows
            .retain(|start, _| match start.0.checked_add(window) {
                Some(end) => end > now.0,
                None => true,
            });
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
            preview.refresh_ready_at = Tick(preview.refresh_ready_at.0.max(precharge_done_at.0));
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

    pub(crate) fn prepare_refresh(
        &mut self,
        now: Tick,
    ) -> Result<PreparedCommands<'_>, TimingError> {
        let mut preview = self.clone();
        preview.advance(now);
        let mut commands: [Option<PreparedCommand>; 4] = [None; 4];
        let mut next = 0;

        let refresh_at = match preview.earliest(Command::Refresh, now) {
            Ok(at) => at,
            Err(TimingError::BankOpen { .. }) => {
                let precharge = Command::PrechargeAll;
                let precharge_at = preview.earliest(precharge, now)?;
                let precharge_done_at = match preview.commit(precharge, precharge_at)? {
                    CommandOutcome::PrechargeAllDone(at) => at,
                    _ => unreachable!(),
                };
                commands[next] = Some(PreparedCommand {
                    command: precharge,
                    issue_at: precharge_at,
                });
                next += 1;
                preview.earliest(Command::Refresh, precharge_done_at)?
            }
            Err(error) => return Err(error),
        };

        let refresh = Command::Refresh;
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

    fn window_start(&self, tick: Tick) -> Tick {
        let window = self.timing.command_window.0;
        Tick(tick.0 - tick.0 % window)
    }

    fn window_earliest(&self, from: Tick) -> Result<Tick, TimingError> {
        let mut tick = from;
        loop {
            let start = self.window_start(tick);
            let used = self.command_windows.get(&start).copied().unwrap_or(0);
            if used < self.commands_per_window {
                return Ok(tick);
            }
            tick = checked_add(start, self.timing.command_window)?;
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

        let groups = self.bank_groups_per_rank;
        let accessed_group = bank.0 % groups;
        for (index, state) in self.banks.iter_mut().enumerate() {
            let same_group = (index as u32) % groups == accessed_group;
            let (rd_at, wr_at) = if same_group {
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
                    None => Tick(state.act_allowed_at.0.max(self.refresh_done_at.0)),
                }
            }
            Command::Precharge { bank } => {
                let state = self.bank(bank)?;
                if state.open_row.is_none() {
                    return Err(TimingError::BankClosed { bank });
                }
                state.pre_allowed_at
            }
            Command::PrechargeAll => {
                let mut legal = self.refresh_done_at;
                for state in &self.banks {
                    legal = Tick(legal.0.max(state.pre_allowed_at.0));
                }
                legal
            }
            Command::Read { bank, row } => self.open_bank(bank, row)?.rd_allowed_at,
            Command::Write { bank, row } => self.open_bank(bank, row)?.wr_allowed_at,
            Command::Refresh => {
                for (index, state) in self.banks.iter().enumerate() {
                    if let Some(row) = state.open_row {
                        return Err(TimingError::BankOpen {
                            bank: Bank(index as u32),
                            row,
                        });
                    }
                }
                Tick(self.refresh_ready_at.0.max(self.refresh_done_at.0))
            }
        };
        let floor = Tick(legal.0.max(not_before.0).max(self.advanced_to.0));
        if matches!(command, Command::PrechargeAll | Command::Refresh) {
            Ok(floor)
        } else {
            self.window_earliest(floor)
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
        let outcome = match command {
            Command::Activate { bank, row } => {
                let pre_allowed_at = checked_add(tick, self.timing.t_ras)?;
                let rd_allowed_at = checked_add(tick, self.timing.t_rcd)?;
                let wr_allowed_at = checked_add(tick, self.timing.t_rcd_wr)?;
                let act_diff_group = checked_add(tick, self.timing.t_rrd)?;
                let act_same_group = checked_add(tick, self.timing.t_rrd_l)?;

                let limit = self.timing.activation_limit as usize;
                let len = self.act_window.len();
                let (post_len, post_oldest) = if limit == 0 {
                    (0, None)
                } else if len < limit {
                    (
                        len + 1,
                        Some(self.act_window.front().copied().unwrap_or(tick)),
                    )
                } else if limit >= 2 {
                    (limit, self.act_window.get(1).copied())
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
                    self.act_window.push_back(tick);
                    while self.act_window.len() > limit {
                        self.act_window.pop_front();
                    }
                }

                let groups = self.bank_groups_per_rank;
                let accessed_group = bank.0 % groups;
                let state = self.bank_mut(bank)?;
                state.open_row = Some(row);
                state.row_accesses = 0;
                state.pre_allowed_at = Tick(state.pre_allowed_at.0.max(pre_allowed_at.0));
                state.rd_allowed_at = Tick(state.rd_allowed_at.0.max(rd_allowed_at.0));
                state.wr_allowed_at = Tick(state.wr_allowed_at.0.max(wr_allowed_at.0));

                for (index, state) in self.banks.iter_mut().enumerate() {
                    let same_group = (index as u32) % groups == accessed_group;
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
                CommandOutcome::Activated
            }
            Command::Precharge { bank } => {
                let act_allowed_at = checked_add(tick, self.timing.t_rp)?;
                let pre_allowed_at = checked_add(tick, self.timing.t_ppd)?;
                for state in &mut self.banks {
                    state.pre_allowed_at = Tick(state.pre_allowed_at.0.max(pre_allowed_at.0));
                }
                let state = self.bank_mut(bank)?;
                state.open_row = None;
                state.act_allowed_at = Tick(state.act_allowed_at.0.max(act_allowed_at.0));
                self.refresh_ready_at = Tick(self.refresh_ready_at.0.max(act_allowed_at.0));
                CommandOutcome::Precharged
            }
            Command::PrechargeAll => {
                let pre_done_at = checked_add(tick, self.timing.t_rp)?;
                for state in &mut self.banks {
                    state.open_row = None;
                    state.act_allowed_at = Tick(state.act_allowed_at.0.max(pre_done_at.0));
                    state.pre_allowed_at = Tick(state.pre_allowed_at.0.max(tick.0));
                }
                self.refresh_ready_at = Tick(self.refresh_ready_at.0.max(pre_done_at.0));
                CommandOutcome::PrechargeAllDone(pre_done_at)
            }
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
                self.refresh_ready_at = Tick(self.refresh_ready_at.0.max(data_end.0));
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
                self.refresh_ready_at = Tick(self.refresh_ready_at.0.max(data_end.0));
                CommandOutcome::WriteDataEnd(data_end)
            }
            Command::Refresh => {
                let ref_done_at = checked_add(tick, self.timing.t_rfc)?;
                self.refresh_done_at = Tick(self.refresh_done_at.0.max(ref_done_at.0));
                CommandOutcome::RefreshedUntil(ref_done_at)
            }
        };
        if !matches!(command, Command::PrechargeAll | Command::Refresh) {
            let start = self.window_start(tick);
            *self.command_windows.entry(start).or_insert(0) += 1;
        }
        Ok(outcome)
    }
}

#[cfg(test)]
mod tests;
