use super::config::BANKS_PER_RANK;
use super::timing::{Burst, Device, TimingError};
use crate::clock::Tick;

pub(crate) fn choose(
    device: &Device,
    now: Tick,
    min_column: Tick,
    candidates: &[Burst],
) -> Result<Option<usize>, TimingError> {
    let mut banks = [None; BANKS_PER_RANK as usize];
    let mut ready_hit = None;
    let mut pending_hit = None;
    for (index, &burst) in candidates.iter().enumerate() {
        let timing = device.candidate(burst, now, min_column)?;
        let (_, miss) = banks[burst.bank.0 as usize].get_or_insert((timing, None));
        if !timing.row_hit {
            miss.get_or_insert(index);
        } else if timing.column_allowed_at <= min_column {
            ready_hit.get_or_insert(index);
        } else {
            pending_hit.get_or_insert(index);
        }
    }
    if ready_hit.is_some() {
        return Ok(ready_hit);
    }

    let mut earliest_miss: Option<usize> = None;
    let mut found_seamless_bank = false;
    let mut hidden_bank_prep = false;
    let mut min_activate: Option<Tick> = None;
    for (timing, miss) in banks.into_iter().flatten() {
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
