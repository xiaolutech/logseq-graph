//! Public graph reads of the configured task workflow.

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
fn quoted_and_unrecognized_workflows_do_not_block_graph_open() {
    let graph = TempGraph::new("preferred-workflow-compat");
    for (value, expected) in [
        ("\"todo\"", PreferredWorkflow::Todo),
        ("\"now\"", PreferredWorkflow::Now),
        ("\"TODO\"", PreferredWorkflow::Todo),
        (":NOW", PreferredWorkflow::Now),
        (":unknown", PreferredWorkflow::Now),
        ("\"unknown\"", PreferredWorkflow::Now),
        ("false", PreferredWorkflow::Now),
    ] {
        graph.write_config(&format!(
            "{{:preferred-workflow {value} :journal/page-title-format \"yyyy-MM-dd\"}}"
        ));
        let opened = graph.open();
        assert_eq!(
            opened.preferred_workflow().expect("read workflow"),
            expected
        );
        assert_eq!(
            logseq_graph::source::journal_page_title_format(&graph.graph_root()),
            "yyyy-MM-dd"
        );
    }
}
