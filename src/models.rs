//! Model selection from `models.lock.json`: a model is chosen **by name**, its file is located by a fixed rule per `source`,
//! and its sha256 is checked against the lock. Nothing here guesses a path.
use crate::gguf::{detect_template, file_type_name, read_meta, Meta, Template};
use crate::sha256::sha256_file;
use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Deserialize)]
pub struct PinInfo { pub tag: String, pub commit: String }

#[derive(Debug, Clone, Deserialize)]
pub struct ModelEntry {
    pub name: String,
    /// `ollama` (blob located through the Ollama manifest) or `file` (`<models_dir>/<name>.gguf`, nothing else).
    pub source: String,
    pub quant: String,
    pub format: String,
    #[serde(default)]
    pub sha256: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ModelLock { pub llama_cpp: PinInfo, pub models: Vec<ModelEntry> }

impl ModelLock {
    pub fn load(path: &Path) -> Result<ModelLock, ModelError> {
        let t = std::fs::read_to_string(path).map_err(|e| ModelError::Io(format!("{}: {}", path.display(), e)))?;
        serde_json::from_str(&t).map_err(|e| ModelError::Io(format!("{}: {}", path.display(), e)))
    }
    pub fn names(&self) -> Vec<String> { self.models.iter().map(|m| m.name.clone()).collect() }
}

#[derive(Debug)]
pub enum ModelError {
    Unknown { name: String, known: Vec<String> },
    NotFound { name: String, looked: Vec<String> },
    HashMismatch { name: String, lock: String, actual: String },
    Io(String),
}
impl std::fmt::Display for ModelError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ModelError::Unknown { name, known } => write!(f, "model {:?} is not in models.lock.json (known: {})", name, known.join(", ")),
            ModelError::NotFound { name, looked } => write!(f, "model {:?} is in the lock file but its file was not found; looked at: {}", name, looked.join("; ")),
            ModelError::HashMismatch { name, lock, actual } => write!(f, "model {:?}: sha256 of the file is {} but models.lock.json says {}", name, actual, lock),
            ModelError::Io(s) => write!(f, "{}", s),
        }
    }
}
impl std::error::Error for ModelError {}

#[derive(Debug, Clone, Default)]
pub struct ModelSearch { pub ollama_roots: Vec<PathBuf>, pub models_dir: Option<PathBuf> }

impl ModelSearch {
    pub fn from_env() -> ModelSearch {
        let mut roots = vec![];
        if let Ok(p) = std::env::var("OLLAMA_MODELS") { roots.push(PathBuf::from(p)); }
        if let Ok(h) = std::env::var("HOME") { roots.push(PathBuf::from(h).join(".ollama/models")); }
        roots.push("/usr/share/ollama/.ollama/models".into());
        roots.push("/var/lib/ollama/.ollama/models".into());
        ModelSearch { ollama_roots: roots.into_iter().filter(|r| r.join("manifests").is_dir()).collect(), models_dir: std::env::var("MPODOL_MODELS_DIR").ok().map(PathBuf::from) }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verify { /// hash the whole file (a few seconds per GB)
    Full, /// trust the lock/blob name; only for tests and quick diagnostics
    Skip }

#[derive(Debug, Clone)]
pub struct ResolvedModel {
    pub name: String,
    pub path: PathBuf,
    /// The real sha256 of the file when `Verify::Full`; otherwise what the lock says (possibly empty).
    pub sha256: String,
    pub quant: String,
    pub template: Template,
    pub template_how: String,
    pub warnings: Vec<String>,
}

fn ollama_blob(root: &Path, name: &str) -> Result<Option<PathBuf>, ModelError> {
    let (base, tag) = name.split_once(':').unwrap_or((name, "latest"));
    let mut cands: Vec<PathBuf> = vec![root.join("manifests/registry.ollama.ai/library").join(base).join(tag), root.join("manifests/registry.ollama.ai").join(base).join(tag)];
    // manifests/*/*/base/tag and manifests/*/base/tag
    if let Ok(hosts) = std::fs::read_dir(root.join("manifests")) {
        for h in hosts.flatten() {
            cands.push(h.path().join(base).join(tag));
            if let Ok(nss) = std::fs::read_dir(h.path()) { for n in nss.flatten() { cands.push(n.path().join(base).join(tag)); } }
        }
    }
    let Some(man) = cands.into_iter().find(|c| c.is_file()) else { return Ok(None) };
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&man).map_err(|e| ModelError::Io(e.to_string()))?).map_err(|e| ModelError::Io(format!("{}: {}", man.display(), e)))?;
    for layer in v["layers"].as_array().map(|a| a.as_slice()).unwrap_or(&[]) {
        if layer["mediaType"] == "application/vnd.ollama.image.model" {
            let d = layer["digest"].as_str().unwrap_or("").replace(':', "-");
            return Ok(Some(root.join("blobs").join(d)));
        }
    }
    Ok(None)
}

pub fn resolve(lock: &ModelLock, name: &str, search: &ModelSearch, verify: Verify) -> Result<ResolvedModel, ModelError> {
    let entry = lock.models.iter().find(|m| m.name == name).ok_or_else(|| ModelError::Unknown { name: name.into(), known: lock.names() })?;
    let mut looked = vec![];
    let path = match entry.source.as_str() {
        "ollama" => {
            let mut found = None;
            for r in &search.ollama_roots {
                looked.push(format!("ollama manifests in {}", r.display()));
                if let Some(b) = ollama_blob(r, name)? { if b.is_file() { found = Some(b); break; } else { looked.push(format!("blob {} (listed in the manifest, absent)", b.display())); } }
            }
            if search.ollama_roots.is_empty() { looked.push("no Ollama models directory (set OLLAMA_MODELS)".into()); }
            found
        }
        "file" => match &search.models_dir {
            Some(d) => { let p = d.join(format!("{}.gguf", name)); looked.push(p.display().to_string()); if p.is_file() { Some(p) } else { None } }
            None => { looked.push("MPODOL_MODELS_DIR is not set (file models live at <MPODOL_MODELS_DIR>/<name>.gguf)".into()); None }
        },
        other => return Err(ModelError::Io(format!("model {:?}: unknown source {:?} in the lock file", name, other))),
    };
    let path = path.ok_or_else(|| ModelError::NotFound { name: name.into(), looked })?;
    let mut warnings = vec![];
    let sha = match verify {
        Verify::Full => {
            let actual = sha256_file(&path).map_err(|e| ModelError::Io(format!("{}: {}", path.display(), e)))?;
            if let Some(l) = &entry.sha256 { if !l.eq_ignore_ascii_case(&actual) { return Err(ModelError::HashMismatch { name: name.into(), lock: l.clone(), actual }); } }
            else { warnings.push(format!("lock file has no sha256 for {:?}; recorded {} from the file", name, actual)); }
            actual
        }
        Verify::Skip => { warnings.push("sha256 NOT verified (Verify::Skip)".into()); entry.sha256.clone().unwrap_or_default() }
    };
    let meta = read_meta(&path);
    if let Some(Meta::Int(ft)) = meta.get("general.file_type") {
        if let Some(q) = file_type_name(*ft) { if q != entry.quant { warnings.push(format!("GGUF general.file_type says {} but the lock says {}", q, entry.quant)); } }
    }
    let lock_fmt = Template::parse(&entry.format);
    let (mut t, mut how) = detect_template(&meta, name, lock_fmt.unwrap_or(Template::Chatml));
    if how.starts_with("UNVERIFIED") || how.starts_with("UNRECOGNIZED") {
        if let Some(l) = lock_fmt { t = l; how = format!("{} (embedded template not recognized; format taken from the lock file)", l.name()); }
    } else if lock_fmt.map(|l| l != t).unwrap_or(false) {
        warnings.push(format!("embedded template says {} but the lock says {}; using the embedded one", t.name(), entry.format));
    }
    Ok(ResolvedModel { name: name.into(), path, sha256: sha, quant: entry.quant.clone(), template: t, template_how: how, warnings })
}

/// A GGUF given by PATH (no lock entry): hash it, read its metadata, pick the prompt format from its own template.
/// For diagnostics (scripts/smoke-real.sh). The quantization comes from `general.file_type` when it is in the known table.
pub fn resolve_file(path: &Path, name: &str) -> Result<ResolvedModel, ModelError> {
    if !path.is_file() { return Err(ModelError::NotFound { name: name.into(), looked: vec![path.display().to_string()] }); }
    let sha = sha256_file(path).map_err(|e| ModelError::Io(format!("{}: {}", path.display(), e)))?;
    let meta = read_meta(path);
    let quant = match meta.get("general.file_type") { Some(Meta::Int(ft)) => file_type_name(*ft).unwrap_or("unknown").to_string(), _ => "unknown".to_string() };
    let (template, template_how) = detect_template(&meta, name, Template::Chatml);
    let mut warnings = vec![];
    if template_how.starts_with("UNVERIFIED") || template_how.starts_with("UNRECOGNIZED") { warnings.push(format!("prompt format not verified: {}", template_how)); }
    Ok(ResolvedModel { name: name.into(), path: path.to_path_buf(), sha256: sha, quant, template, template_how, warnings })
}
