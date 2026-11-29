use super::*;

const CAPTURE: &str = include_str!("../../../../fixtures/corpus/query-graph-logseq-0.10.9.json");

#[derive(Debug, Eq, Ord, PartialEq, PartialOrd)]
struct Block<'a> {
    page: &'a str,
    text: &'a str,
    task: Option<&'a str>,
    priority: Option<&'a str>,
}

impl<'a> Block<'a> {
    fn read(row: &'a Value, page: &'a Value, text: &str, task: &str) -> Self {
        Self {
            page: page.as_str().expect("written page title"),
            text: row[text].as_str().expect("block text"),
            task: row[task].as_str(),
            priority: row["priority"].as_str(),
        }
    }

    fn first_line(&self) -> &str {
        self.text.lines().next().expect("nonempty block")
    }
}

fn rows(value: &Value) -> &[Value] {
    value.as_array().expect("array of query hits")
}

fn official_blocks(value: &Value) -> Vec<Block<'_>> {
    rows(value)
        .iter()
        .map(|row| Block::read(row, &row["page"]["originalName"], "content", "marker"))
        .collect()
}

fn our_blocks(value: &Value) -> Vec<Block<'_>> {
    rows(&value["blocks"])
        .iter()
        .map(|row| Block::read(row, &row["page"], "text", "task"))
        .collect()
}

#[test]
fn simple_queries_match_logseq_0_10_9_desktop_capture() {
    let capture: Value = serde_json::from_str(CAPTURE).expect("official capture");
    assert_eq!(capture["schema"], "logseq-graph/official-query-baseline/1");
    assert_eq!(capture["method"], "logseq.DB.q");
    assert_eq!(capture["logseq_version"], "0.10.9");
    let today = capture["today"].as_str().expect("official capture day");
    let sandbox = Sandbox::new("official-queries");
    fs::remove_dir_all(sandbox.graph_root()).expect("remove default fixture");
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(capture["graph"]["source"].as_str().expect("graph source"));
    for name in capture["graph"]["files_sha256"]
        .as_object()
        .expect("graph file manifest")
        .keys()
    {
        let contents = fs::read_to_string(source.join(name)).expect("read public fixture file");
        sandbox.write(name, &contents);
    }
    let server = Server::start_without_watcher(&sandbox.graph_root(), "official-queries");
    for (name, case) in capture["cases"].as_object().expect("named cases") {
        let query = case["args"][0].as_str().expect("captured DSL");
        let official = &case["result"];
        let response = server.call(
            "logseq.Graph.query",
            with_options(query, json!({"today": today, "limit": 100})),
        );
        if assert_refusal(name, query, official, &response) {
            continue;
        }
        let ours = response.result();
        assert_eq!(ours["today"], today, "{name}: {query}");
        assert_eq!(ours["truncated"], false, "{name}: {query}");
        if name == "page-property" {
            assert!(rows(&ours["blocks"]).is_empty());
            assert_eq!(rows(official).len(), 1);
            assert_eq!(official[0]["originalName"], ours["pages"][0]["name"]);
            assert_eq!(
                ours["pages"],
                json!([{"name": "Tagged", "kind": "page", "journal_date": null}])
            );
            continue;
        }
        assert!(rows(&ours["pages"]).is_empty(), "{name}: {query}: {ours}");
        compare_blocks(name, official, &ours);
    }
}

fn assert_refusal(name: &str, query: &str, official: &Value, response: &Response) -> bool {
    let reason = match name {
        "advanced" | "deadline" | "scheduled" | "sort-only" | "no-task-operand" => {
            assert!(official.is_null(), "{name}: {official}");
            match name {
                "sort-only" | "no-task-operand" => "not well formed",
                _ => "not part of the simple-query grammar",
            }
        }
        "invalid-task" | "invalid-priority" | "timestamp-between" => {
            assert!(rows(official).is_empty(), "{name}: {official}");
            if name == "timestamp-between" {
                "not part of the simple-query grammar"
            } else {
                "not an argument"
            }
        }
        "relative-unknown-unit" | "relative-unknown-word" => {
            let mut hits = official_blocks(official);
            hits.sort_unstable();
            if name == "relative-unknown-unit" {
                assert_order(&hits, &["Q1 today", "Q1 tomorrow"]);
            } else {
                assert_order(&hits, &["Q1 yesterday", "Q1 today"]);
            }
            "not an argument"
        }
        "bad-title" | "invalid-leap-day" | "non-english-title" => {
            assert!(
                official["error"]
                    .as_str()
                    .unwrap_or_default()
                    .starts_with("Insufficient bindings:"),
                "{name}: {official}"
            );
            "does not name a journal page"
        }
        "title-two-digit-year" => {
            assert_order(&official_blocks(official), &["Q1 leap day"]);
            "does not name a journal page"
        }
        "sort-in-and" | "sort-in-not" | "sort-in-or" | "sort-twice" | "sort-invalid-order"
        | "sample" => {
            let expected = match name {
                "sort-in-and" => &["TODO [#A] Q1 middle first", "TODO [#B] Q1 high"][..],
                "sort-in-not" | "sort-in-or" => &ASC[..],
                "sample" => &["DONE [#C] Q1 middle second"][..],
                _ => &DESC[..],
            };
            assert_official_rank_order(&official_blocks(official), expected);
            match name {
                "sort-twice" => "not well formed",
                "sort-invalid-order" => "not an argument",
                _ => "not part of the simple-query grammar",
            }
        }
        "all-page-tags" => {
            assert_eq!(rows(official).len(), 1);
            assert_eq!(official[0]["name"], "query-probe");
            "not part of the simple-query grammar"
        }
        _ => return false,
    };
    let error = response.json();
    assert_eq!(response.status, 400, "{name}: {error}");
    assert_eq!(error["code"], -32602, "{name}: {error}");
    assert_eq!(error["data"]["kind"], "invalid-query", "{name}: {error}");
    assert_eq!(error["data"]["parameter"], "query", "{name}: {error}");
    assert_eq!(error["data"]["value"], query, "{name}: {error}");
    assert!(
        error["data"]["reason"]
            .as_str()
            .unwrap_or_default()
            .contains(reason),
        "{name}: expected {reason:?}: {error}"
    );
    true
}

const ASC: [&str; 4] = [
    "DOING [#A] Q1 low",
    "DONE [#C] Q1 middle second",
    "TODO [#A] Q1 middle first",
    "TODO [#B] Q1 high",
];
const DESC: [&str; 4] = [ASC[3], ASC[1], ASC[2], ASC[0]];
const NO_RANK: &str = "TODO Q1 no rank";

fn assert_order(blocks: &[Block<'_>], expected: &[&str]) {
    let lines: Vec<_> = blocks.iter().map(Block::first_line).collect();
    assert_eq!(lines, expected);
}

fn assert_official_rank_order(blocks: &[Block<'_>], expected: &[&str]) {
    let mut lines: Vec<_> = blocks.iter().map(Block::first_line).collect();
    if let Some(tie) = expected.windows(2).position(|pair| pair == &ASC[1..3]) {
        lines[tie..tie + 2].sort_unstable();
    }
    assert_eq!(lines, expected);
}

fn compare_blocks(name: &str, official: &Value, ours: &Value) {
    let mut ours = our_blocks(ours);
    match name {
        "integer-day" => {
            assert_eq!(official["error"], "Doesn't support name: 20240229");
            assert_order(&ours, &["Q1 leap day"]);
            return;
        }
        "content-case" => {
            assert!(rows(official).is_empty());
            assert_order(&ours, &["Q1 leap day"]);
            return;
        }
        _ => {}
    }
    let mut official = official_blocks(official);
    match name {
        "sort-asc" => {
            assert_official_rank_order(&official, &ASC);
            assert_order(&ours, &[ASC[0], ASC[2], ASC[1], ASC[3]]);
        }
        "sort-desc" | "sort-default" => {
            assert_official_rank_order(&official, &DESC);
            assert_order(&ours, &[ASC[3], ASC[2], ASC[1], ASC[0]]);
        }
        "sort-ties-and-missing" => {
            assert_official_rank_order(&official, &[ASC[0], NO_RANK, ASC[1], ASC[2], ASC[3]]);
            assert_order(&ours, &[ASC[0], ASC[2], ASC[1], ASC[3], NO_RANK]);
        }
        "sort-missing-desc" => {
            assert_official_rank_order(&official, &[ASC[3], ASC[1], ASC[2], NO_RANK, ASC[0]]);
            assert_order(&ours, &[ASC[3], ASC[2], ASC[1], ASC[0], NO_RANK]);
        }
        "sort-key" => {
            // The literal key matches no official property, so all official sort keys tie.
            assert_order(&ours, &[ASC[3], ASC[0], ASC[2], ASC[1]]);
        }
        "sort-canonical-key" => {
            assert_eq!(ours, official, "{name}: exact sort order");
            return;
        }
        _ => assert!(!name.starts_with("sort-"), "{name}: missing order contract"),
    }
    // Unsorted Logseq DB rows need not be emitted in the projection's page/preorder order.
    // Sorted cases have already checked the order apart from documented upstream ties.
    ours.sort_unstable();
    official.sort_unstable();
    assert_eq!(ours, official, "{name}: normalized hit facts");
}

#[test]
fn desktop_capture_records_planning_and_resolves_both_embed_refs() {
    let capture: Value = serde_json::from_str(CAPTURE).expect("official capture");
    let tree = &capture["page_tree"];
    assert_eq!(tree["method"], "logseq.Editor.getPageBlocksTree");
    assert_eq!(tree["args"], json!(["Query Cases"]));
    let find = |prefix: &str| {
        rows(&tree["result"])
            .iter()
            .find(|row| {
                row["content"]
                    .as_str()
                    .unwrap_or_default()
                    .starts_with(prefix)
            })
            .unwrap_or_else(|| panic!("missing tree row starting with {prefix}"))
    };
    let task = find("TODO [#B] Q1 high");
    assert_eq!(task["scheduled"], 20240229);
    assert_eq!(task["deadline"], 20240301);
    assert_eq!(task["repeated?"], true);

    let embed = find("Q1 embeds ");
    let target = find("Q1 embedded target");
    assert_eq!(target["uuid"], "22222222-2222-4222-8222-222222222222");
    let refs = rows(&embed["refs"]);
    assert!(refs.contains(&json!({"id": target["id"]})));
    assert!(refs.contains(&json!({"id": embed["page"]["id"]})));
}
