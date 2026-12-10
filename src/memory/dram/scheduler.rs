use super::timing::{Burst, Device, TimingError};
use crate::clock::Tick;
use std::collections::{BTreeMap, BTreeSet};

pub(crate) fn choose(
    device: &Device,
    now: Tick,
    min_column: Tick,
    candidates: &[Burst],
) -> Result<Option<usize>, TimingError> {
    let timings = candidates
        .iter()
        .map(|burst| device.candidate(*burst, now, min_column))
        .collect::<Result<Vec<_>, _>>()?;

    let mut banks = BTreeMap::new();
    for (burst, timing) in candidates.iter().zip(timings.iter()) {
        banks.entry(burst.bank.0).or_insert((
            timing.activate_at,
            timing.column_at,
            timing.hidden_prep,
        ));
    }

    let mut mask = BTreeSet::new();
    let mut found_seamless_bank = false;
    let mut hidden_bank_prep = false;
    let mut min_activate: Option<Tick> = None;
    for (bank, (activate_at, column_at, hidden)) in &banks {
        let seamless = column_at.0 <= min_column.0;
        let earliest = min_activate.map_or(true, |min| activate_at.0 <= min.0);
        if !seamless && (found_seamless_bank || !earliest) {
            continue;
        }
        if !found_seamless_bank
            && (seamless || min_activate.map_or(true, |min| activate_at.0 < min.0))
        {
            mask.clear();
        }
        found_seamless_bank |= seamless;
        hidden_bank_prep = *hidden;
        mask.insert(*bank);
        min_activate = Some(*activate_at);
    }

    let mut selected = None;
    let mut found_hidden_bank = false;
    let mut found_prepped_pkt = false;
    let mut found_earliest_pkt = false;
    for (position, (burst, timing)) in candidates.iter().zip(timings.iter()).enumerate() {
        if timing.row_hit {
            if timing.column_allowed_at.0 <= min_column.0 {
                selected = Some(position);
                break;
            } else if !found_hidden_bank && !found_prepped_pkt {
                selected = Some(position);
                found_prepped_pkt = true;
            }
        } else if !found_earliest_pkt && mask.contains(&burst.bank.0) {
            found_earliest_pkt = true;
            found_hidden_bank = hidden_bank_prep;
            if hidden_bank_prep || !found_prepped_pkt {
                selected = Some(position);
            }
        }
    }
    Ok(selected)
}

#[cfg(test)]
mod tests;
