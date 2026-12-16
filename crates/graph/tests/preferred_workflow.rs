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
