//! Python bindings (G0 skeleton).

use pyo3::prelude::*;

#[pymodule]
fn _native(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("__version__", chronograph_core::VERSION)?;
    Ok(())
}
