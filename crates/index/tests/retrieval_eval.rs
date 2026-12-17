mod retrieval_support;

use retrieval_support as eval;

#[test]
fn retrieval_dataset_is_well_formed() {
    let corpus = eval::load_corpus().expect("load corpus");
    let queries = eval::load_queries().expect("load queries");
    let problems = eval::validate(&corpus, &queries);
    assert!(
        problems.is_empty(),
        "dataset problems:\n{}",
        problems.join("\n")
    );
}

#[test]
fn lexical_retrieval_meets_floors() {
    let corpus = eval::load_corpus().expect("load corpus");
    let queries = eval::load_queries().expect("load queries");
    let brain = eval::index_corpus(&corpus).expect("index corpus in temp vault");
    let report = eval::run(
        &brain.index,
        "lexical",
        corpus.docs.len(),
        &queries.queries,
        None,
    )
    .expect("run queries");

    eprintln!("{}", eval::render_table(&report));
    eprintln!("{}", eval::render_failures(&report, 60));
    if let Some(path) = std::env::var_os("THATTHING_EVAL_REPORT") {
        eval::write_report_json(std::path::Path::new(&path), &report).expect("write report");
    }

    let again = eval::run(
        &brain.index,
        "lexical",
        corpus.docs.len(),
        &queries.queries,
        None,
    )
    .expect("rerun queries");
    for (a, b) in report.outcomes.iter().zip(&again.outcomes) {
        assert_eq!(a.hits, b.hits, "{} ranked differently on rerun", a.id);
    }

    assert_eq!(
        report.overall.filter_violations, 0,
        "hits ignored a space or type filter"
    );

    let floors = eval::floors_path();
    if std::env::var_os("THATTHING_EVAL_UPDATE_FLOORS").is_some() {
        eval::write_floors(&floors, &report).expect("write floors");
        eprintln!("wrote {}", floors.display());
        return;
    }
    let violations = eval::check_floors(&floors, &report).expect("read floors");
    assert!(
        violations.is_empty(),
        "retrieval quality fell below evals/retrieval/floors.json:\n{}\n\
         If the drop is intended, rerun with THATTHING_EVAL_UPDATE_FLOORS=1 and commit the new floors.",
        violations.join("\n")
    );
}
