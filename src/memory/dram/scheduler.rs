use super::config::BANKS_PER_RANK;
use super::timing::{Burst, Device, TimingError};
use crate::clock::Tick;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SchedulerPolicy {
    Fcfs,
    #[default]
    Frfcfs,
}

pub(crate) fn choose_with_policy(
    device: &Device,
    now: Tick,
    min_column: Tick,
    candidates: impl IntoIterator<Item = Burst>,
    policy: SchedulerPolicy,
) -> Result<Option<usize>, TimingError> {
    match policy {
        SchedulerPolicy::Frfcfs => choose(device, now, min_column, candidates),
        SchedulerPolicy::Fcfs => {
            let mut candidates = candidates.into_iter();
            let Some(burst) = candidates.next() else {
                return Ok(None);
            };
            device.row_hit_at(burst)?;
            Ok(Some(0))
        }
    }
}

pub(crate) fn choose(
    device: &Device,
    now: Tick,
    min_column: Tick,
    candidates: impl IntoIterator<Item = Burst>,
) -> Result<Option<usize>, TimingError> {
    let mut banks = [None; BANKS_PER_RANK as usize];
    let mut ready_hit = None;
    let mut pending_hit = None;
    for (index, burst) in candidates.into_iter().enumerate() {
        let hit = device.row_hit_at(burst)?;
        let (_, miss) = banks[burst.bank.0 as usize].get_or_insert((burst, None));
        match hit {
            None => {
                miss.get_or_insert(index);
            }
            Some(at) if at <= min_column => {
                ready_hit.get_or_insert(index);
            }
            Some(_) => {
                pending_hit.get_or_insert(index);
            }
        }
    }
    if ready_hit.is_some() {
        return Ok(ready_hit);
    }
    if banks.iter().flatten().all(|(_, miss)| miss.is_none()) {
        return Ok(pending_hit);
    }

    let mut earliest_miss: Option<usize> = None;
    let mut found_seamless_bank = false;
    let mut hidden_bank_prep = false;
    let mut min_activate: Option<Tick> = None;
    for (burst, miss) in banks.into_iter().flatten() {
        let timing = device.bank_preparation(burst, now, min_column)?;
        let seamless = timing.column_at <= min_column;
        let earliest = min_activate.is_none_or(|min| timing.activate_at <= min);
        if !seamless && (found_seamless_bank || !earliest) {
            continue;
        }
        if !found_seamless_bank
            && (seamless || min_activate.is_none_or(|min| timing.activate_at < min))
        {
            earliest_miss = None;
        }
        found_seamless_bank |= seamless;
        hidden_bank_prep = timing.hidden_prep;
        if let Some(index) = miss {
            earliest_miss = Some(earliest_miss.map_or(index, |old| old.min(index)));
        }
        min_activate = Some(timing.activate_at);
    }
    Ok(if hidden_bank_prep {
        earliest_miss.or(pending_hit)
    } else {
        pending_hit.or(earliest_miss)
    })
}

#[cfg(test)]
mod tests;
