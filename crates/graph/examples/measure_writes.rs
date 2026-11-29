//! Paired write timings on disposable fixtures: cargo run --release -p logseq-graph
//! --example measure_writes -- <public-docs-graph>

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use logseq_graph::domain::{BlockId, BlockSelector};
use logseq_graph::engine::{Graph, OpenOptions};

fn median(values: &mut [Duration]) -> f64 {
    values.sort_unstable();
    values[values.len() / 2].as_secs_f64() * 1_000.0
}

fn open(root: &Path, index: &Path) -> (Graph, Duration) {
    let start = Instant::now();
    let graph = Graph::open(OpenOptions::new(root, index)).expect("open");
    (graph, start.elapsed())
}

fn fixture(root: &Path, docs: Option<&Path>, referrers: usize) {
    for name in ["logseq", "pages", "journals"] {
        let directory = root.join(name);
        fs::create_dir_all(&directory).expect("fixture directory");
        if let Some(docs) = docs {
            for entry in fs::read_dir(docs.join(name)).expect("corpus directory") {
                let entry = entry.expect("corpus file");
                if entry.path().extension().is_some_and(|ext| ext == "md")
                    || entry.file_name() == "config.edn"
                {
                    fs::copy(entry.path(), directory.join(entry.file_name())).expect("copy corpus");
                }
            }
        }
    }
    fs::write(root.join("pages/Paired Bench Alpha.md"), "- subject\n").expect("subject");
    let pages = if docs.is_some() { referrers } else { 10_000 };
    for n in 0..pages {
        let tail = if docs.is_some() {
            String::new()
        } else {
            "- shared [[Paired Bench Topic]] with searchable words 中文\n".repeat(9)
        };
        let head = if n < referrers {
            "- see [[Paired Bench Alpha]]\n"
        } else {
            "- shared [[Paired Bench Topic]] with searchable words 中文\n"
        };
        fs::write(
            root.join(format!("pages/Paired Bench Ref {n:05}.md")),
            format!("{head}{tail}"),
        )
        .expect("referrer");
    }
}

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn main() {
    let docs = PathBuf::from(std::env::args_os().nth(1).expect("path to public corpus"));
    let root = std::env::temp_dir().join(format!("logseq-measure-writes-{}", std::process::id()));
    fs::create_dir(&root).expect("create scratch");
    let scratch = Scratch(root);
    for (name, docs) in [("docs", Some(docs.as_path())), ("synthetic", None)] {
        for referrers in [0, 10, 1_000, 10_000] {
            let root = scratch.0.join(format!("{name}-{referrers}"));
            fixture(&root, docs, referrers);
            let (mut graph, _) = open(&root, &root.join("live.db"));
            let mut samples = [Duration::ZERO; 3];
            for i in 0..4 {
                let names = ["Paired Bench Alpha", "Paired Bench Omega"];
                let start = Instant::now();
                graph
                    .rename_page_current(names[i % 2], names[1 - i % 2])
                    .expect("rename");
                if i > 0 {
                    samples[i - 1] = start.elapsed();
                }
            }
            println!("{name} rename {referrers}: {:.2} ms", median(&mut samples));
        }
    }
    let root = scratch.0.join("large-page");
    fs::create_dir_all(root.join("pages")).expect("large-page directory");
    let id = "01234567-89ab-cdef-0123-456789abcdef";
    let body = "- TODO shared [[Paired Bench Topic]] #searchable 中文\n".repeat(6_185);
    fs::write(
        root.join("pages/Large.md"),
        format!("- updated words\n  id:: {id}\n{body}"),
    )
    .expect("large page");
    let mut cold = [Duration::ZERO; 5];
    for (n, sample) in cold.iter_mut().enumerate() {
        *sample = open(&root, &root.join(format!("cold-{n}.db"))).1;
    }
    println!("cold 6186 blocks: {:.2} ms", median(&mut cold));
    let (mut graph, _) = open(&root, &root.join("live.db"));
    let selector = BlockSelector::Durable(BlockId::parse(id).expect("selector"));
    let mut append = [Duration::ZERO; 5];
    let mut update = [Duration::ZERO; 5];
    for i in 0..6 {
        let start = Instant::now();
        graph
            .update_block(&selector, ["changed words", "updated words"][i % 2])
            .expect("update");
        let elapsed = start.elapsed();
        let start = Instant::now();
        graph
            .append_block("Large", "another [[Paired Bench Topic]] #searchable 中文")
            .expect("append");
        if i > 0 {
            append[i - 1] = start.elapsed();
            update[i - 1] = elapsed;
        }
    }
    println!("update 6186-6191 blocks: {:.2} ms", median(&mut update));
    println!("append 6186-6191 blocks: {:.2} ms", median(&mut append));
}
