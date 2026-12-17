//! Selecting a model from models.lock.json: by name, by rule, hash-checked, never by guessing.
use mpodol_core::gguf::Template;
use mpodol_core::models::{resolve, ModelError, ModelLock, ModelSearch, Verify};
use mpodol_core::sha256::sha256_hex;
use std::path::PathBuf;

fn s(b: &mut Vec<u8>, x: &str) { b.extend((x.len() as u64).to_le_bytes()); b.extend(x.as_bytes()); }
fn gguf(tpl: &str, file_type: u32) -> Vec<u8> {
    let mut b = b"GGUF".to_vec();
    b.extend(3u32.to_le_bytes()); b.extend(0u64.to_le_bytes()); b.extend(2u64.to_le_bytes());
    s(&mut b, "general.file_type"); b.extend(4u32.to_le_bytes()); b.extend(file_type.to_le_bytes());
    s(&mut b, "tokenizer.chat_template"); b.extend(8u32.to_le_bytes()); s(&mut b, tpl);
    b
}
fn dir(tag: &str) -> PathBuf { let d = std::env::temp_dir().join(format!("mpodol-models-{}-{}", tag, std::process::id())); let _ = std::fs::remove_dir_all(&d); std::fs::create_dir_all(&d).unwrap(); d }

fn lock(entries: &str) -> ModelLock {
    serde_json::from_str(&format!(r#"{{"llama_cpp":{{"tag":"b13039","commit":"e07f2c6cb5a89f7a6439f39656fc24d2ad80455e"}},"models":[{}]}}"#, entries)).unwrap()
}

#[test]
fn the_real_lock_file_loads_and_names_the_shortlist() {
    let l = ModelLock::load(std::path::Path::new("models.lock.json")).unwrap();
    assert_eq!(l.llama_cpp.tag, "b13039");
    assert!(l.names().contains(&"qwen3:0.6b".to_string()));
}

#[test]
fn ollama_blob_is_found_through_the_manifest_and_hash_checked() {
    let root = dir("ollama");
    let blob = gguf("<|im_start|>{{m}}{% if enable_thinking %}<think>{% endif %}", 15);
    let sha = sha256_hex(&blob);
    std::fs::create_dir_all(root.join("blobs")).unwrap();
    std::fs::write(root.join("blobs").join(format!("sha256-{}", sha)), &blob).unwrap();
    let mdir = root.join("manifests/registry.ollama.ai/library/qwen3");
    std::fs::create_dir_all(&mdir).unwrap();
    std::fs::write(mdir.join("0.6b"), format!(r#"{{"layers":[{{"mediaType":"application/vnd.ollama.image.template","digest":"sha256:x"}},{{"mediaType":"application/vnd.ollama.image.model","digest":"sha256:{}"}}]}}"#, sha)).unwrap();
    let search = ModelSearch { ollama_roots: vec![root.clone()], models_dir: None };

    let l = lock(&format!(r#"{{"name":"qwen3:0.6b","source":"ollama","quant":"Q4_K_M","format":"chatml-nothink","sha256":"{}"}}"#, sha));
    let m = resolve(&l, "qwen3:0.6b", &search, Verify::Full).unwrap();
    assert_eq!(m.sha256, sha);
    assert_eq!(m.template, Template::ChatmlNothink);
    assert!(m.warnings.is_empty(), "{:?}", m.warnings);

    // wrong hash in the lock -> refuse, naming both
    let bad = lock(r#"{"name":"qwen3:0.6b","source":"ollama","quant":"Q4_K_M","format":"chatml-nothink","sha256":"0000000000000000000000000000000000000000000000000000000000000000"}"#);
    match resolve(&bad, "qwen3:0.6b", &search, Verify::Full) { Err(ModelError::HashMismatch { actual, .. }) => assert_eq!(actual, sha), o => panic!("{:?}", o.map(|m| m.path)) }

    // a blob that was corrupted after the lock was written is caught (PLANTED: flip one byte)
    let blobp = root.join("blobs").join(format!("sha256-{}", sha));
    let mut c = std::fs::read(&blobp).unwrap(); let n = c.len(); c[n - 1] ^= 1; std::fs::write(&blobp, c).unwrap();
    assert!(matches!(resolve(&l, "qwen3:0.6b", &search, Verify::Full), Err(ModelError::HashMismatch { .. })));
}

#[test]
fn unknown_names_and_missing_files_are_refused_with_what_was_tried() {
    let l = lock(r#"{"name":"a","source":"file","quant":"Q8_0","format":"chatml","sha256":null},{"name":"b:1","source":"ollama","quant":"Q4_K_M","format":"llama3","sha256":null}"#);
    let search = ModelSearch::default();
    match resolve(&l, "nope", &search, Verify::Full) { Err(ModelError::Unknown { known, .. }) => assert_eq!(known, vec!["a", "b:1"]), o => panic!("{:?}", o.map(|m| m.path)) }
    let e = resolve(&l, "a", &search, Verify::Full).unwrap_err().to_string();
    assert!(e.contains("MPODOL_MODELS_DIR"), "{}", e);
    let e = resolve(&l, "b:1", &search, Verify::Full).unwrap_err().to_string();
    assert!(e.contains("OLLAMA_MODELS"), "{}", e);
}

#[test]
fn file_source_is_exactly_models_dir_slash_name_and_records_the_hash_when_the_lock_has_none() {
    let d = dir("file");
    let blob = gguf("<|im_start|>x", 7);
    std::fs::write(d.join("a.gguf"), &blob).unwrap();
    std::fs::write(d.join("a-other.gguf"), b"not this one").unwrap(); // must never be picked up by guessing
    let l = lock(r#"{"name":"a","source":"file","quant":"Q8_0","format":"chatml","sha256":null}"#);
    let m = resolve(&l, "a", &ModelSearch { ollama_roots: vec![], models_dir: Some(d) }, Verify::Full).unwrap();
    assert_eq!(m.sha256, sha256_hex(&blob));
    assert!(m.warnings.iter().any(|w| w.contains("no sha256")));
    assert_eq!(m.template, Template::Chatml);
}

#[test]
fn quant_and_format_disagreements_are_reported_not_hidden() {
    let d = dir("dis");
    std::fs::write(d.join("a.gguf"), gguf("<|start_header_id|>", 15)).unwrap(); // really llama3, Q4_K_M
    let l = lock(r#"{"name":"a","source":"file","quant":"Q8_0","format":"chatml","sha256":null}"#);
    let m = resolve(&l, "a", &ModelSearch { ollama_roots: vec![], models_dir: Some(d) }, Verify::Skip).unwrap();
    assert_eq!(m.template, Template::Llama3, "the embedded template wins");
    let w = m.warnings.join(" | ");
    assert!(w.contains("file_type says Q4_K_M") && w.contains("embedded template says llama3"), "{}", w);
}
