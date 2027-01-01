//! PyO3 aggregator. Re-exports kairos-core and kairos-risk into one module.
use pyo3::prelude::*;

#[pymodule]
fn _libkairos(_py: Python<'_>, m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    Ok(())
}
