//! Minimal GGUF metadata reader and prompt-format detection. A port of `gguf_meta`, `detect_template` and `render_prompt`
//! from scripts/mpodol_eval.py (kept in step with it; tests/gguf_parity.rs runs both on the same files). std only.
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

pub const WANT: [&str; 4] = ["general.architecture", "general.name", "general.file_type", "tokenizer.chat_template"];

#[derive(Debug, Clone, PartialEq)]
pub enum Meta { Str(String), Int(i64), Float(f64), Bool(bool) }

impl Meta {
    pub fn as_str(&self) -> Option<&str> { if let Meta::Str(s) = self { Some(s) } else { None } }
}

fn fixed(t: u32) -> Option<u64> {
    Some(match t { 0 | 1 | 7 => 1, 2 | 3 => 2, 4 | 5 | 6 => 4, 10 | 11 | 12 => 8, _ => return None })
}

/// Never fatal: returns whatever was read before a problem, `{}` for a non-GGUF or an unsupported version (same as Python).
pub fn read_meta(path: &Path) -> HashMap<String, Meta> {
    let mut out = HashMap::new();
    let _ = (|| -> std::io::Result<()> {
        let mut f = std::io::BufReader::new(std::fs::File::open(path)?);
        let mut magic = [0u8; 4];
        f.read_exact(&mut magic)?;
        if &magic != b"GGUF" { return Ok(()); }
        let ver = rd_u32(&mut f)?;
        let _tensors = rd_u64(&mut f)?;
        let nkv = rd_u64(&mut f)?;
        if ver != 2 && ver != 3 { return Ok(()); }
        for _ in 0..nkv {
            let key = String::from_utf8_lossy(&rd_bytes(&mut f)?).into_owned();
            let t = rd_u32(&mut f)?;
            let keep = WANT.contains(&key.as_str());
            let v = value(&mut f, t, keep)?;
            if let (true, Some(v)) = (keep, v) { out.insert(key, v); }
            if WANT.iter().all(|k| out.contains_key(*k)) { break; }
        }
        Ok(())
    })();
    out
}

fn rd_u32<R: Read>(f: &mut R) -> std::io::Result<u32> { let mut b = [0; 4]; f.read_exact(&mut b)?; Ok(u32::from_le_bytes(b)) }
fn rd_u64<R: Read>(f: &mut R) -> std::io::Result<u64> { let mut b = [0; 8]; f.read_exact(&mut b)?; Ok(u64::from_le_bytes(b)) }
fn rd_bytes<R: Read>(f: &mut R) -> std::io::Result<Vec<u8>> {
    let n = rd_u64(f)?;
    if n > (1 << 28) { return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "implausible string length")); }
    let mut v = vec![0u8; n as usize];
    f.read_exact(&mut v)?;
    Ok(v)
}

fn value<R: Read + Seek>(f: &mut R, t: u32, keep: bool) -> std::io::Result<Option<Meta>> {
    if t == 8 { let s = rd_bytes(f)?; return Ok(if keep { Some(Meta::Str(String::from_utf8_lossy(&s).into_owned())) } else { None }); }
    if let Some(n) = fixed(t) {
        let mut raw = vec![0u8; n as usize];
        f.read_exact(&mut raw)?;
        if !keep { return Ok(None); }
        let le = |b: &[u8]| { let mut a = [0u8; 8]; a[..b.len()].copy_from_slice(b); u64::from_le_bytes(a) };
        return Ok(Some(match t {
            0 => Meta::Int(raw[0] as i64), 1 => Meta::Int(raw[0] as i8 as i64),
            2 => Meta::Int(le(&raw) as i64), 3 => Meta::Int(le(&raw) as u16 as i16 as i64),
            4 => Meta::Int(le(&raw) as i64), 5 => Meta::Int(le(&raw) as u32 as i32 as i64),
            6 => Meta::Float(f32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]) as f64),
            7 => Meta::Bool(raw[0] != 0),
            10 => Meta::Int(le(&raw) as i64), 11 => Meta::Int(le(&raw) as i64),
            _ => Meta::Float(f64::from_le_bytes([raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7]])),
        }));
    }
    if t == 9 {
        let et = rd_u32(f)?;
        let n = rd_u64(f)?;
        if let Some(sz) = fixed(et) { f.seek(SeekFrom::Current((sz * n) as i64))?; }
        else { for _ in 0..n { let ln = rd_u64(f)?; f.seek(SeekFrom::Current(ln as i64))?; } }
        return Ok(None);
    }
    Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "bad gguf type"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Template { Chatml, ChatmlNothink, Llama3, DeepseekCoder, Gemma, Zephyr, Raw }
impl Template {
    pub fn name(&self) -> &'static str {
        match self { Template::Chatml => "chatml", Template::ChatmlNothink => "chatml-nothink", Template::Llama3 => "llama3", Template::DeepseekCoder => "deepseek-coder", Template::Gemma => "gemma", Template::Zephyr => "zephyr", Template::Raw => "raw" }
    }
    pub fn parse(s: &str) -> Option<Template> {
        Some(match s { "chatml" => Template::Chatml, "chatml-nothink" => Template::ChatmlNothink, "llama3" => Template::Llama3, "deepseek-coder" => Template::DeepseekCoder, "gemma" => Template::Gemma, "zephyr" => Template::Zephyr, "raw" => Template::Raw, _ => return None })
    }
}

/// Pick the prompt format from the model's OWN embedded chat template (fallback: the name). The second value says how sure we are.
pub fn detect_template(meta: &HashMap<String, Meta>, tag: &str, default: Template) -> (Template, String) {
    let tpl = meta.get("tokenizer.chat_template").and_then(|m| m.as_str()).unwrap_or("");
    let low = tag.to_lowercase();
    if !tpl.is_empty() {
        if tpl.contains("<|start_header_id|>") { return (Template::Llama3, "embedded template".into()); }
        if tpl.contains("### Instruction") && tpl.contains("### Response") { return (Template::DeepseekCoder, "embedded template (approximate: system text then ### Instruction / ### Response)".into()); }
        if tpl.contains("<start_of_turn>") { return (Template::Gemma, "embedded template (plain Gemma turns; a specialised tool format, e.g. FunctionGemma's, is NOT reproduced)".into()); }
        if tpl.contains("<|im_start|>") {
            if tpl.contains("<think>") || tpl.contains("enable_thinking") || low.contains("qwen3") { return (Template::ChatmlNothink, "embedded template, reasoning-capable: empty think block pre-closed".into()); }
            return (Template::Chatml, "embedded template".into());
        }
        if tpl.contains("<|user|>") && tpl.contains("<|assistant|>") { return (Template::Zephyr, "embedded template".into()); }
        return (default, format!("UNRECOGNIZED embedded template, using {}", default.name()));
    }
    if low.contains("gpt2") || low.contains("gpt-2") { return (Template::Raw, "name (base model)".into()); }
    if low.contains("qwen3") { return (Template::ChatmlNothink, "name only (no embedded template): empty think block pre-closed".into()); }
    (default, format!("UNVERIFIED (no embedded template found), using {}", default.name()))
}

/// Same layouts as `render_prompt` in the Python, with the system text and the user turn supplied by the caller.
pub fn render_prompt(system: &str, user: &str, t: Template) -> String {
    match t {
        Template::Chatml => format!("<|im_start|>system\n{}<|im_end|>\n<|im_start|>user\n{}<|im_end|>\n<|im_start|>assistant\n", system, user),
        Template::ChatmlNothink => format!("<|im_start|>system\n{}<|im_end|>\n<|im_start|>user\n{}<|im_end|>\n<|im_start|>assistant\n<think>\n\n</think>\n\n", system, user),
        Template::DeepseekCoder => format!("{}\n### Instruction:\n{}\n### Response:\n", system, user),
        Template::Gemma => format!("<start_of_turn>user\n{}\n{}<end_of_turn>\n<start_of_turn>model\n", system, user),
        Template::Llama3 => format!("<|start_header_id|>system<|end_header_id|>\n\n{}<|eot_id|><|start_header_id|>user<|end_header_id|>\n\n{}<|eot_id|><|start_header_id|>assistant<|end_header_id|>\n\n", system, user),
        Template::Zephyr => format!("<|system|>\n{}</s>\n<|user|>\n{}</s>\n<|assistant|>\n", system, user),
        Template::Raw => format!("{}\nTask: {}\nAction: ", system, user),
    }
}

/// GGUF `general.file_type` -> quantization name, for the common ones. `None` = not in this table.
pub fn file_type_name(ft: i64) -> Option<&'static str> {
    Some(match ft { 0 => "F32", 1 => "F16", 2 => "Q4_0", 3 => "Q4_1", 7 => "Q8_0", 8 => "Q5_0", 9 => "Q5_1", 10 => "Q2_K", 11 => "Q3_K_S", 12 => "Q3_K_M", 13 => "Q3_K_L", 14 => "Q4_K_S", 15 => "Q4_K_M", 16 => "Q5_K_S", 17 => "Q5_K_M", 18 => "Q6_K", _ => return None })
}
