//! The Rust GGUF reader / template detection / prompt rendering must agree with scripts/mpodol_eval.py on the same files.
use mpodol_core::gguf::{detect_template, read_meta, render_prompt, Meta, Template};
use std::io::Write;
use std::path::PathBuf;
use std::process::Command;

enum V { S(&'static str), U32(u32), U64(u64), I8(i8), F32(f32), B(bool), ArrStr(Vec<&'static str>), ArrU32(Vec<u32>) }
fn s(buf: &mut Vec<u8>, x: &str) { buf.extend((x.len() as u64).to_le_bytes()); buf.extend(x.as_bytes()); }
fn gguf(ver: u32, kvs: &[(&str, V)]) -> Vec<u8> {
    let mut b = b"GGUF".to_vec();
    b.extend(ver.to_le_bytes()); b.extend(0u64.to_le_bytes()); b.extend((kvs.len() as u64).to_le_bytes());
    for (k, v) in kvs {
        s(&mut b, k);
        match v {
            V::S(x) => { b.extend(8u32.to_le_bytes()); s(&mut b, x); }
            V::U32(x) => { b.extend(4u32.to_le_bytes()); b.extend(x.to_le_bytes()); }
            V::U64(x) => { b.extend(10u32.to_le_bytes()); b.extend(x.to_le_bytes()); }
            V::I8(x) => { b.extend(1u32.to_le_bytes()); b.push(*x as u8); }
            V::F32(x) => { b.extend(6u32.to_le_bytes()); b.extend(x.to_le_bytes()); }
            V::B(x) => { b.extend(7u32.to_le_bytes()); b.push(*x as u8); }
            V::ArrStr(a) => { b.extend(9u32.to_le_bytes()); b.extend(8u32.to_le_bytes()); b.extend((a.len() as u64).to_le_bytes()); for x in a { s(&mut b, x); } }
            V::ArrU32(a) => { b.extend(9u32.to_le_bytes()); b.extend(4u32.to_le_bytes()); b.extend((a.len() as u64).to_le_bytes()); for x in a { b.extend(x.to_le_bytes()); } }
        }
    }
    b
}
fn tmp(name: &str, bytes: &[u8]) -> PathBuf {
    let p = std::env::temp_dir().join(format!("mpodol-gguf-{}-{}.gguf", name, std::process::id()));
    std::fs::File::create(&p).unwrap().write_all(bytes).unwrap();
    p
}
const PY: &str = r#"
import sys, json
sys.path.insert(0, "scripts")
import mpodol_eval as ev
path, tag = sys.argv[1], sys.argv[2]
meta = ev.gguf_meta(path)
t, how = ev.detect_template(meta, tag, "chatml")
print(json.dumps({"meta": meta, "tpl": t, "how": how}))
"#;
fn py(path: &PathBuf, tag: &str) -> serde_json::Value {
    let o = Command::new("python3").args(["-c", PY, path.to_str().unwrap(), tag]).output().unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    serde_json::from_slice(&o.stdout).unwrap()
}

#[test]
fn reader_and_detection_agree_with_python() {
    let tpl_llama = "{{ '<|start_header_id|>' + role }}";
    let tpl_deepseek = "{{ '### Instruction:' }} ... {{ '### Response:' }}";
    let tpl_gemma = "<start_of_turn>user";
    let tpl_chatml = "<|im_start|>{{role}}";
    let tpl_think = "<|im_start|>{{m}}{% if enable_thinking %}<think>{% endif %}";
    let tpl_zephyr = "<|user|> x <|assistant|>";
    let cases: Vec<(&str, Vec<u8>, &str)> = vec![
        ("llama3", gguf(3, &[("general.architecture", V::S("llama")), ("tokenizer.chat_template", V::S(tpl_llama))]), "llama3.2_1b"),
        ("deepseek", gguf(3, &[("general.name", V::S("ds")), ("tokenizer.chat_template", V::S(tpl_deepseek))]), "deepseek-coder"),
        ("gemma", gguf(3, &[("tokenizer.chat_template", V::S(tpl_gemma))]), "gemma"),
        ("chatml", gguf(3, &[("tokenizer.chat_template", V::S(tpl_chatml))]), "qwen2.5-coder"),
        ("think", gguf(3, &[("tokenizer.chat_template", V::S(tpl_think))]), "x"),
        ("qwen3name", gguf(3, &[("tokenizer.chat_template", V::S(tpl_chatml))]), "qwen3_0.6b"),
        ("zephyr", gguf(3, &[("tokenizer.chat_template", V::S(tpl_zephyr))]), "tinyllama"),
        ("unrecognized", gguf(3, &[("tokenizer.chat_template", V::S("hello"))]), "m"),
        ("notpl_qwen3", gguf(3, &[("general.architecture", V::S("qwen3"))]), "qwen3:0.6b"),
        ("notpl_gpt2", gguf(3, &[("general.architecture", V::S("gpt2"))]), "gpt2-small"),
        ("notpl_other", gguf(3, &[("general.architecture", V::S("llama"))]), "something"),
        ("v2", gguf(2, &[("general.file_type", V::U32(15)), ("tokenizer.chat_template", V::S(tpl_chatml))]), "m"),
        // keys of every type before the interesting ones; arrays must be skipped correctly
        ("types", gguf(3, &[("a.u64", V::U64(7)), ("a.i8", V::I8(-3)), ("a.f", V::F32(1.5)), ("a.b", V::B(true)),
            ("tokenizer.ggml.tokens", V::ArrStr(vec!["a", "bb", "ccc"])), ("a.arr", V::ArrU32(vec![1, 2, 3, 4])),
            ("general.file_type", V::U32(7)), ("general.architecture", V::S("llama")), ("tokenizer.chat_template", V::S(tpl_llama)), ("general.name", V::S("n"))]), "m"),
        ("badversion", gguf(1, &[("tokenizer.chat_template", V::S(tpl_chatml))]), "m"),
        ("notgguf", b"hello world, this is not a gguf file".to_vec(), "m"),
        ("truncated", { let mut b = gguf(3, &[("general.architecture", V::S("llama")), ("tokenizer.chat_template", V::S(tpl_llama))]); b.truncate(b.len() - 20); b }, "m"),
        ("empty", vec![], "m"),
    ];
    for (name, bytes, tag) in cases {
        let p = tmp(name, &bytes);
        let mine = read_meta(&p);
        let (t, how) = detect_template(&mine, tag, Template::Chatml);
        let theirs = py(&p, tag);
        let tm = theirs["meta"].as_object().unwrap();
        if name == "truncated" {
            // DELIBERATE DIFFERENCE (Rust stricter): Python's f.read(n) returns a short string on a truncated file, so it
            // reports a CUT-OFF chat template as if complete; Rust refuses a short read and keeps only what was fully read.
            // A partial template could pick the wrong prompt format, so Rust's behaviour is the one to keep.
            assert_eq!(mine.keys().cloned().collect::<Vec<_>>(), vec!["general.architecture".to_string()]);
            let py_tpl = tm["tokenizer.chat_template"].as_str().unwrap();
            assert!(py_tpl.len() < "{{ '<|start_header_id|>' + role }}".len(), "python returned a truncated template: {:?}", py_tpl);
            let _ = std::fs::remove_file(&p);
            continue;
        }
        assert_eq!(mine.len(), tm.len(), "[{}] key sets differ: rust={:?} py={:?}", name, mine.keys().collect::<Vec<_>>(), tm.keys().collect::<Vec<_>>());
        for (k, v) in tm {
            let m = mine.get(k).unwrap_or_else(|| panic!("[{}] rust lacks {}", name, k));
            match (m, v) {
                (Meta::Str(a), serde_json::Value::String(b)) => assert_eq!(a, b, "[{}] {}", name, k),
                (Meta::Int(a), serde_json::Value::Number(b)) => assert_eq!(*a, b.as_i64().unwrap(), "[{}] {}", name, k),
                other => panic!("[{}] {} type mismatch {:?}", name, k, other),
            }
        }
        assert_eq!(t.name(), theirs["tpl"].as_str().unwrap(), "[{}] template", name);
        assert_eq!(how, theirs["how"].as_str().unwrap(), "[{}] how", name);
        let _ = std::fs::remove_file(&p);
    }
}

#[test]
fn prompts_render_exactly_like_python() {
    let out = Command::new("python3").args(["-c", r#"
import sys, json
sys.path.insert(0, "scripts")
import mpodol_eval as ev
r = {t: ev.render_prompt("do the thing", t) for t in ["chatml","chatml-nothink","deepseek-coder","gemma","llama3","zephyr","raw"]}
print(json.dumps({"system": ev.SYSTEM, "r": r}))"#]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let j: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let system = j["system"].as_str().unwrap();
    for (name, want) in j["r"].as_object().unwrap() {
        let t = Template::parse(name).unwrap();
        assert_eq!(render_prompt(system, "do the thing", t), want.as_str().unwrap(), "template {}", name);
    }
    // the reasoning-capable format must end with a CLOSED empty think block (Phase 0: 0 leaks in 144 outputs)
    assert!(render_prompt("s", "u", Template::ChatmlNothink).ends_with("<think>\n\n</think>\n\n"));
}
