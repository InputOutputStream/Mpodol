//! Write the grammar-validation corpus to a directory: one `.gbnf` per case,
//! plus one input file per accept/reject sample. Consumed by
//! `scripts/gbnf-validate.sh`, which drives llama.cpp's own validator over it.
use std::fs;
use std::io::Write;

fn main() {
    let out = std::env::args().nth(1).unwrap_or_else(|| "/tmp/mpodol-corpus".to_string());
    fs::create_dir_all(&out).expect("create corpus dir");
    let mut manifest = fs::File::create(format!("{}/manifest.tsv", out)).unwrap();

    for case in mpodol_core::grammar::validation_corpus() {
        let g = mpodol_core::grammar::compile_step(&case.step)
            .unwrap_or_else(|e| panic!("{} failed to compile: {}", case.name, e));
        let gpath = format!("{}/{}.gbnf", out, case.name);
        fs::write(&gpath, &g.gbnf).unwrap();

        for (i, s) in case.accepts.iter().enumerate() {
            let p = format!("{}/{}.accept.{}.txt", out, case.name, i);
            fs::write(&p, s).unwrap();
            writeln!(manifest, "accept\t{}\t{}\t{}", case.name, gpath, p).unwrap();
        }
        for (i, s) in case.rejects.iter().enumerate() {
            let p = format!("{}/{}.reject.{}.txt", out, case.name, i);
            fs::write(&p, s).unwrap();
            writeln!(manifest, "reject\t{}\t{}\t{}", case.name, gpath, p).unwrap();
        }
    }
    println!("corpus written to {}", out);
}
