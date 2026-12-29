//! Validate original identities.
use super::*;

pub(super) fn validate_closure(
    scan: &Scan<'_>,
    reaching: &ReachingPlan,
    options: &PipelineOptions,
    budget: usize,
) -> Result<()> {
    let functions = scan.functions.len();
    ensure!(
        functions <= budget / 128,
        "native pipeline closure exceeds metadata budget"
    );
    for &function in reaching
        .activations
        .iter()
        .chain(&reaching.control_reachable)
    {
        ensure!(
            (function as usize) < functions,
            "native pipeline closure has unknown function"
        );
    }
    ensure!(
        reaching.tail_sites.len() <= budget / 64,
        "native pipeline tail sites exceed metadata budget"
    );
    for point in &reaching.tail_sites {
        ensure!(
            scan.functions
                .get(point.function as usize)
                .and_then(|f| f.body.as_ref())
                .is_some_and(|body| body.range.contains(&point.offset)),
            "native pipeline tail site is outside its source body"
        );
    }
    for function in &options.boundaries {
        ensure!(
            reaching.activations.contains(function)
                && scan.functions[*function as usize].body.is_some(),
            "native pipeline boundary is not a selected source body"
        );
    }
    Ok(())
}
