use super::RequestClass;

/// Asserts that a request outside any scope is of class demand, that a scope sets the class of
/// what runs within it, that an inner scope sets its own and the outer one's holds again after
/// it, and that a task spawned within a scope is outside it.
#[tokio::test]
async fn a_scope_sets_the_class_of_what_runs_within_it_and_a_spawned_task_is_outside() {
    assert_eq!(RequestClass::current(), RequestClass::Demand);
    let seen = RequestClass::Prepare
        .scope(async {
            let outer = RequestClass::current();
            let inner = RequestClass::Metadata
                .scope(async { RequestClass::current() })
                .await;
            let after = RequestClass::current();
            let spawned = tokio::spawn(async { RequestClass::current() })
                .await
                .unwrap();
            (outer, inner, after, spawned)
        })
        .await;
    assert_eq!(
        seen,
        (
            RequestClass::Prepare,
            RequestClass::Metadata,
            RequestClass::Prepare,
            RequestClass::Demand
        )
    );
    assert_eq!(RequestClass::current(), RequestClass::Demand);
}

/// Asserts the order of the classes, best first, their ranks and their names.
#[test]
fn the_classes_are_ordered_best_first_and_named() {
    let names: Vec<String> = RequestClass::ALL.iter().map(ToString::to_string).collect();
    assert_eq!(names, ["metadata", "demand", "prepare", "background"]);
    let ranks: Vec<usize> = RequestClass::ALL.iter().map(|c| c.rank()).collect();
    assert_eq!(ranks, [0, 1, 2, 3]);
    assert!(RequestClass::Metadata < RequestClass::Demand);
    assert!(RequestClass::Demand < RequestClass::Prepare);
    assert!(RequestClass::Prepare < RequestClass::Background);
    assert_eq!(RequestClass::default(), RequestClass::Demand);
}
