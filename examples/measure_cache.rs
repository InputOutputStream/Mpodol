//! Print the failure-cache on/off comparison (docs/failure-cache-design.md §6).
//!
//! STUB BACKEND: every number here comes from hand-written scripts, not a model.
fn main() {
    let dir = std::path::PathBuf::from(
        std::env::args().nth(1).unwrap_or_else(|| "/tmp/mpodol-measure".to_string()),
    );
    let rows = mpodol_core::agent::measure_cache_effect(&dir);
    print!("{}", mpodol_core::agent::format_metrics(&rows));
}
