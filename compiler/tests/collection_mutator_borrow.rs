use moshc::{lexer::tokenize, parser::parse, source_ownership::check_program};

fn check(source: &str) -> Result<(), Vec<moshc::source_ownership::SourceOwnershipError>> {
    let tokens = tokenize(source).expect("source should tokenize");
    let program = parse(&tokens).expect("source should parse");
    check_program(&program)
}

#[test]
fn collection_mutator_conflicts_with_shared_borrow_in_same_call() {
    let source = "function inspect(values: List, marker: Int):\n    print(marker)\nmut items = [1]\ninspect(&items, push(items, 2))\n";
    let errors = check(source).expect_err("push must not overlap a live shared borrow");
    assert!(errors.iter().any(|error| error.message.contains("conflicting") || error.message.contains("borrow")));
}

#[test]
fn nested_collection_mutator_conflicts_with_shared_borrow_of_parent() {
    let source = "function inspect(values: List, marker: Int):\n    print(marker)\nmut matrix = [[1]]\ninspect(&matrix, push(matrix[0], 2))\n";
    let errors = check(source).expect_err("nested push must conflict with a shared borrow of its parent");
    assert!(errors.iter().any(|error| error.message.contains("conflicting") || error.message.contains("borrow")));
}

#[test]
fn mutating_an_unrelated_collection_during_shared_borrow_is_allowed() {
    let source = "function inspect(values: List, marker: Int):\n    print(marker)\nmut observed = [1]\nmut unrelated = [2]\ninspect(&observed, push(unrelated, 3))\n";
    assert!(check(source).is_ok());
}
