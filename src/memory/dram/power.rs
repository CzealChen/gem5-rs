use super::config::{PowerSpec, Timing};
use super::controller::Statistics;

#[derive(Clone, Copy, Default)]
pub(crate) struct PowerUsage {
    pub activations: u64,
    pub precharges: u64,
    pub active_ticks: u64,
    pub precharge_ticks: u64,
    pub reads: u64,
    pub writes: u64,
    pub refreshes: u64,
}

pub(crate) struct PowerModel {
    power: PowerSpec,
    timing: Timing,
    ticks_per_second: u64,
}

impl PowerModel {
    pub(crate) fn new(power: PowerSpec, timing: Timing, ticks_per_second: u64) -> Self {
        Self {
            power,
            timing,
            ticks_per_second,
        }
    }

    pub(crate) fn update(&self, stats: &mut Statistics, usage: PowerUsage) {
        let active_powerdown_ticks = stats.active_powerdown_ticks;
        let precharge_powerdown_ticks = stats.precharge_powerdown_ticks;
        let self_refresh_ticks = stats.self_refresh_ticks;
        let activation_energy_pj = domain_energy_pj(
            [
                self.power.idd0_ma[0].saturating_sub(self.power.idd3n_ma[0]),
                self.power.idd0_ma[1].saturating_sub(self.power.idd3n_ma[1]),
            ],
            self.power.voltage_mv,
            u128::from(self.timing.t_ras.0) * u128::from(usage.activations),
            self.ticks_per_second,
        );
        let precharge_energy_pj = domain_energy_pj(
            [
                self.power.idd0_ma[0].saturating_sub(self.power.idd2n_ma[0]),
                self.power.idd0_ma[1].saturating_sub(self.power.idd2n_ma[1]),
            ],
            self.power.voltage_mv,
            u128::from(self.timing.t_rp.0) * u128::from(usage.precharges),
            self.ticks_per_second,
        );
        let read_energy_pj = domain_energy_pj(
            [
                self.power.idd4r_ma[0].saturating_sub(self.power.idd3n_ma[0]),
                self.power.idd4r_ma[1].saturating_sub(self.power.idd3n_ma[1]),
            ],
            self.power.voltage_mv,
            u128::from(self.timing.t_burst.0) * u128::from(usage.reads),
            self.ticks_per_second,
        );
        let write_energy_pj = domain_energy_pj(
            [
                self.power.idd4w_ma[0].saturating_sub(self.power.idd3n_ma[0]),
                self.power.idd4w_ma[1].saturating_sub(self.power.idd3n_ma[1]),
            ],
            self.power.voltage_mv,
            u128::from(self.timing.t_burst.0) * u128::from(usage.writes),
            self.ticks_per_second,
        );
        let refresh_energy_pj = domain_energy_pj(
            [
                self.power.idd5_ma[0].saturating_sub(self.power.idd3n_ma[0]),
                self.power.idd5_ma[1].saturating_sub(self.power.idd3n_ma[1]),
            ],
            self.power.voltage_mv,
            u128::from(self.timing.t_rfc.0) * u128::from(usage.refreshes),
            self.ticks_per_second,
        );
        let background_energy_pj = [
            (self.power.idd3n_ma, usage.active_ticks),
            (self.power.idd2n_ma, usage.precharge_ticks),
            (self.power.idd3p_ma, active_powerdown_ticks),
            (self.power.idd2p_ma, precharge_powerdown_ticks),
            (self.power.idd6_ma, self_refresh_ticks),
        ]
        .into_iter()
        .map(|(current, ticks)| {
            domain_energy_pj(
                current,
                self.power.voltage_mv,
                u128::from(ticks),
                self.ticks_per_second,
            )
        })
        .fold(0u64, u64::saturating_add);
        let energy_pj = [
            activation_energy_pj,
            precharge_energy_pj,
            read_energy_pj,
            write_energy_pj,
            refresh_energy_pj,
            background_energy_pj,
        ]
        .into_iter()
        .fold(0u64, u64::saturating_add);
        let total_ticks = [
            usage.active_ticks,
            usage.precharge_ticks,
            active_powerdown_ticks,
            precharge_powerdown_ticks,
            self_refresh_ticks,
        ]
        .into_iter()
        .fold(0u64, u64::saturating_add);
        let average_power_uw = if total_ticks == 0 {
            0
        } else {
            let numerator = u128::from(energy_pj) * u128::from(self.ticks_per_second);
            let denominator = u128::from(total_ticks) * 1_000_000;
            u64::try_from(numerator / denominator).unwrap_or(u64::MAX)
        };
        stats.activations = usage.activations;
        stats.precharges = usage.precharges;
        stats.active_ticks = usage.active_ticks;
        stats.precharge_ticks = usage.precharge_ticks;
        stats.activation_energy_pj = activation_energy_pj;
        stats.precharge_energy_pj = precharge_energy_pj;
        stats.read_energy_pj = read_energy_pj;
        stats.write_energy_pj = write_energy_pj;
        stats.refresh_energy_pj = refresh_energy_pj;
        stats.background_energy_pj = background_energy_pj;
        stats.energy_pj = energy_pj;
        stats.average_power_uw = average_power_uw;
    }
}

fn energy_pj(current_ma: u64, voltage_mv: u64, ticks: u128, ticks_per_second: u64) -> u64 {
    if current_ma == 0 || voltage_mv == 0 || ticks == 0 || ticks_per_second == 0 {
        return 0;
    }
    let numerator = u128::from(current_ma) * u128::from(voltage_mv) * ticks * 1_000_000;
    u64::try_from(numerator / u128::from(ticks_per_second)).unwrap_or(u64::MAX)
}

fn domain_energy_pj(
    current_ma: [u64; 2],
    voltage_mv: [u64; 2],
    ticks: u128,
    ticks_per_second: u64,
) -> u64 {
    energy_pj(current_ma[0], voltage_mv[0], ticks, ticks_per_second).saturating_add(energy_pj(
        current_ma[1],
        voltage_mv[1],
        ticks,
        ticks_per_second,
    ))
}
