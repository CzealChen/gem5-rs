use crate::board;
use pyo3::{
    exceptions::{PyRuntimeError, PyValueError},
    prelude::*,
};
use std::error::Error;

pyo3::create_exception!(gem5rs._native, ConfigurationError, PyValueError);
pyo3::create_exception!(gem5rs._native, SimulationError, PyRuntimeError);

fn chain(py: Python<'_>, error: &dyn Error, exception: fn(String) -> PyErr) -> PyErr {
    let outer = exception(error.to_string());
    if let Some(source) = error.source() {
        outer.set_cause(py, Some(chain(py, source, exception)));
    }
    outer
}

#[pyclass(frozen, module = "gem5rs._native")]
struct Configuration(board::Configuration);

#[pymethods]
impl Configuration {
    fn restore(&self, py: Python<'_>, data: &[u8]) -> PyResult<Simulation> {
        py.detach(|| self.0.restore(data))
            .map(Simulation)
            .map_err(|e| chain(py, &e, SimulationError::new_err))
    }

    fn start(&self, py: Python<'_>, trace: bool, drain_events: u64) -> PyResult<Simulation> {
        self.0
            .start(trace, drain_events)
            .map(Simulation)
            .map_err(|e| chain(py, &e, SimulationError::new_err))
    }
    fn snapshot(&self) -> &str {
        self.0.snapshot()
    }
    #[pyo3(signature = (events, ticks = u64::MAX, trace = true, drain_events = 1_000_000))]
    fn run(
        &self,
        py: Python<'_>,
        events: u64,
        ticks: u64,
        trace: bool,
        drain_events: u64,
    ) -> PyResult<String> {
        py.detach(|| {
            self.0
                .run_with_drain_budget(events, ticks, trace, drain_events)
        })
        .map_err(|e| chain(py, &e, SimulationError::new_err))
    }
}

#[pyclass(module = "gem5rs._native")]
struct Simulation(board::Simulation);

#[pymethods]
impl Simulation {
    fn checkpoint(&self, py: Python<'_>) -> PyResult<Vec<u8>> {
        py.detach(|| self.0.checkpoint())
            .map_err(|e| chain(py, &e, SimulationError::new_err))
    }

    fn advance<'py>(
        &mut self,
        py: Python<'py>,
        events: u64,
        until: u64,
    ) -> PyResult<Bound<'py, PyAny>> {
        outcome(
            py,
            py.detach(|| self.0.advance(events, crate::clock::Tick(until))),
        )
    }

    fn drain<'py>(&mut self, py: Python<'py>, events: u64) -> PyResult<Bound<'py, PyAny>> {
        outcome(py, py.detach(|| self.0.drain(events)))
    }

    fn close(&mut self, py: Python<'_>) {
        py.detach(|| self.0.close());
    }
}

fn outcome(
    py: Python<'_>,
    result: Result<board::Outcome, board::RunError>,
) -> PyResult<Bound<'_, PyAny>> {
    match result.map_err(|e| chain(py, &e, SimulationError::new_err))? {
        board::Outcome::Paused { events, tick } => {
            Ok((events, tick.0).into_pyobject(py)?.into_any())
        }
        board::Outcome::Finished(result) => Ok(result.into_pyobject(py)?.into_any()),
    }
}

#[pyfunction]
fn build(py: Python<'_>, graph: &str) -> PyResult<Configuration> {
    board::Configuration::build(graph)
        .map(Configuration)
        .map_err(|e| chain(py, &e, ConfigurationError::new_err))
}

#[pyfunction]
fn p6_configure(py: Python<'_>, config: &str) -> PyResult<Configuration> {
    py.detach(|| board::p6::configure(config))
        .map(|(machine, _)| Configuration(machine))
        .map_err(|e| chain(py, e.as_ref(), ConfigurationError::new_err))
}

#[pyfunction]
fn p6_boot(py: Python<'_>, config: &str) -> PyResult<String> {
    py.detach(|| board::p6::run(config, None))
        .map_err(|e| chain(py, e.as_ref(), SimulationError::new_err))
}

#[pyfunction]
fn performance_profile() -> String {
    serde_json::to_string(&*board::performance::MEMORY).expect("serializable performance profile")
}

#[pyfunction]
fn configuration_defaults() -> String {
    serde_json::json!({
        "boot": board::p6::configuration_defaults(),
        "cache": {"next_line_prefetch": crate::memory::cache::next_line_prefetch()},
        "performance_pipeline": board::performance::MEMORY.pipeline,
        "pipeline": crate::cpu::PipelineConfig::default(),
        "sv39": crate::machine::Sv39Config::default(),
    })
    .to_string()
}

#[pyfunction]
fn dma_registers() -> std::collections::BTreeMap<&'static str, u64> {
    crate::devices::dma::abi()
}

#[pymodule]
fn _native(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add(
        "ConfigurationError",
        module.py().get_type::<ConfigurationError>(),
    )?;
    module.add("SimulationError", module.py().get_type::<SimulationError>())?;
    module.add_class::<Configuration>()?;
    module.add_class::<Simulation>()?;
    module.add_function(wrap_pyfunction!(build, module)?)?;
    module.add_function(wrap_pyfunction!(p6_boot, module)?)?;
    module.add_function(wrap_pyfunction!(p6_configure, module)?)?;
    module.add_function(wrap_pyfunction!(configuration_defaults, module)?)?;
    module.add_function(wrap_pyfunction!(performance_profile, module)?)?;
    module.add_function(wrap_pyfunction!(dma_registers, module)?)?;
    Ok(())
}
