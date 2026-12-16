//! Public graph reads of the configured task workflow.

use std::fs;

use logseq_graph::source::PreferredWorkflow;

mod support;

use support::TempGraph;

#[test]
fn preferred_workflow_reads_the_current_graph_config() {
    let graph = TempGraph::new("preferred-workflow");
    let opened = graph.open();
    assert_eq!(
        opened.preferred_workflow().expect("no config file"),
        PreferredWorkflow::Now
    );

    for (config, expected) in [
        ("{:preferred-workflow :todo}", PreferredWorkflow::Todo),
        ("{:preferred-workflow :now}", PreferredWorkflow::Now),
        (
            "{:other {:preferred-workflow :todo}}",
            PreferredWorkflow::Now,
        ),
    ] {
        graph.write_config(config);
        assert_eq!(
            opened.preferred_workflow().expect("read workflow"),
            expected
        );
    }
}

#[test]
fn workflow_values_follow_logseq_name_matching_without_blocking_graph_open() {
    let graph = TempGraph::new("preferred-workflow-compat");
    for (value, expected) in [
        (":now", PreferredWorkflow::Now),
        (":todo", PreferredWorkflow::Todo),
        ("\"todo\"", PreferredWorkflow::Todo),
        ("\"now\"", PreferredWorkflow::Now),
        ("\"TODO\"", PreferredWorkflow::Todo),
        (":NOW", PreferredWorkflow::Now),
        (":later", PreferredWorkflow::Todo),
        ("\"later\"", PreferredWorkflow::Todo),
        ("\"\"", PreferredWorkflow::Todo),
        (":unknown", PreferredWorkflow::Now),
        ("\"unknown\"", PreferredWorkflow::Now),
        ("\"Now\"", PreferredWorkflow::Todo),
        (":now/later", PreferredWorkflow::Todo),
        (":custom/pref-NOW", PreferredWorkflow::Now),
        ("\"now/later\"", PreferredWorkflow::Now),
        ("custom/pref-now", PreferredWorkflow::Now),
        ("now/later", PreferredWorkflow::Todo),
        ("^:marker custom/pref-now", PreferredWorkflow::Now),
        ("\\n", PreferredWorkflow::Todo),
        ("\\}", PreferredWorkflow::Todo),
        ("nil", PreferredWorkflow::Now),
        ("false", PreferredWorkflow::Now),
        ("true", PreferredWorkflow::Now),
        ("-42", PreferredWorkflow::Now),
        ("##NaN", PreferredWorkflow::Now),
        ("[\"now\"]", PreferredWorkflow::Now),
        ("[\\]]", PreferredWorkflow::Now),
        ("(:now)", PreferredWorkflow::Now),
        ("#{:now}", PreferredWorkflow::Now),
        ("{:now true}", PreferredWorkflow::Now),
        ("#:custom{:now true}", PreferredWorkflow::Now),
        ("#inst \"2020-01-01\"", PreferredWorkflow::Now),
    ] {
        graph.write_config(&format!(
            "{{:preferred-workflow {value} :journal/page-title-format \"yyyy-MM-dd\"}}"
        ));
        let opened = graph.open();
        assert_eq!(
            opened.preferred_workflow().expect("read workflow"),
            expected,
            "workflow value: {value}"
        );
        assert_eq!(
            logseq_graph::source::journal_page_title_format(&graph.graph_root()),
            "yyyy-MM-dd"
        );
    }
}

#[test]
fn setting_the_workflow_changes_only_its_top_level_value() {
    let graph = TempGraph::new("set-preferred-workflow");
    graph.write_config(
        "\u{feff}{:ignored {:preferred-workflow :todo},\r\n ;; 配置\r\n :preferred-workflow  :now ; keep\r\n :favorites [\"Alpha\"]}",
    );
    let opened = graph.open();
    opened
        .set_preferred_workflow(PreferredWorkflow::Todo)
        .expect("switch to TODO");
    let path = graph.graph_root().join("logseq/config.edn");
    assert_eq!(
        fs::read_to_string(&path).expect("read written config"),
        "\u{feff}{:ignored {:preferred-workflow :todo},\r\n ;; 配置\r\n :preferred-workflow  :todo ; keep\r\n :favorites [\"Alpha\"]}"
    );
    assert_eq!(
        opened.preferred_workflow().expect("read workflow"),
        PreferredWorkflow::Todo
    );
    opened
        .set_preferred_workflow(PreferredWorkflow::Now)
        .expect("switch back to NOW");
    assert_eq!(
        fs::read_to_string(&path).expect("read written config"),
        "\u{feff}{:ignored {:preferred-workflow :todo},\r\n ;; 配置\r\n :preferred-workflow  :now ; keep\r\n :favorites [\"Alpha\"]}"
    );
}

#[test]
fn setting_the_workflow_separates_a_keyword_from_touching_tokens() {
    let graph = TempGraph::new("compact-preferred-workflow");
    graph.write_config("{:preferred-workflow\"todo\":favorites [\"Alpha\"]}");
    let opened = graph.open();
    opened
        .set_preferred_workflow(PreferredWorkflow::Now)
        .expect("set workflow in a compact map");
    assert_eq!(
        fs::read_to_string(graph.graph_root().join("logseq/config.edn")).expect("read config"),
        "{:preferred-workflow :now :favorites [\"Alpha\"]}"
    );
    assert_eq!(
        opened.preferred_workflow().expect("read edited config"),
        PreferredWorkflow::Now
    );
}

#[test]
fn setting_the_workflow_inserts_it_or_creates_the_config() {
    let graph = TempGraph::new("insert-preferred-workflow");
    let opened = graph.open();
    opened
        .set_preferred_workflow(PreferredWorkflow::Todo)
        .expect("create the config");
    let path = graph.graph_root().join("logseq/config.edn");
    assert_eq!(
        fs::read_to_string(&path).expect("read created config"),
        "{:preferred-workflow :todo}\n"
    );
    graph.write_config(";; head\n{:favorites [\"Alpha\"]} ; tail");
    opened
        .set_preferred_workflow(PreferredWorkflow::Now)
        .expect("insert workflow");
    assert_eq!(
        fs::read_to_string(&path).expect("read written config"),
        ";; head\n{:favorites [\"Alpha\"] :preferred-workflow :now} ; tail"
    );
}

#[test]
fn setting_the_workflow_refuses_a_broken_config_without_writing() {
    let graph = TempGraph::new("invalid-workflow-config");
    let opened = graph.open();
    graph.write_config("{:preferred-workflow :now\n");
    assert!(opened
        .set_preferred_workflow(PreferredWorkflow::Todo)
        .is_err());
    assert_eq!(
        fs::read_to_string(graph.graph_root().join("logseq/config.edn")).expect("read config"),
        "{:preferred-workflow :now\n"
    );
}
