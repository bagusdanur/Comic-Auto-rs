pub mod config;
pub mod db;
pub mod raw_join;
pub mod resource;
pub mod text;
pub mod types;

pub use config::AppConfig;
pub use db::Database;
pub use text::{contains_cjk_script, is_identical_latin_text, normalize_alnum_lower};
pub use types::*;

/// Process-wide singleton ONNX Runtime Environment (`ort` permits only one per process).
pub fn shared_ort_env() -> anyhow::Result<ort::environment::Environment> {
    static ENV: std::sync::OnceLock<ort::environment::Environment> = std::sync::OnceLock::new();
    if let Some(existing) = ENV.get() {
        return Ok(existing.clone());
    }
    let created = ort::init()
        .build()
        .map_err(|e| anyhow::anyhow!("failed to initialize ONNX Runtime env: {e}"))?;
    let _ = ENV.set(created.clone());
    Ok(ENV.get().cloned().unwrap_or(created))
}
