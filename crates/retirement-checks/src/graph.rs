//! Which direct calls need a check before them.
use alloc::{vec, vec::Vec};

/// The program's direct calls between functions it defines, by index among
/// those, that are outside every loop. The calls of function `f` are
/// `calls[ends[f - 1]..ends[f]]`.
#[derive(Default)]
pub(crate) struct Calls {
    pub(crate) calls: Vec<u32>,
    pub(crate) ends: Vec<u32>,
}

impl Calls {
    fn of(&self, function: usize) -> &[u32] {
        let start = if function == 0 {
            0
        } else {
            self.ends[function - 1] as usize
        };
        &self.calls[start..self.ends[function] as usize]
    }
}

/// Whether to check before each call that [`may_close_a_cycle`], in order, so
/// that calls alone cannot keep a thread from a check: recursion that
/// branches (a naive Fibonacci) runs for exponentially long in a bounded
/// stack, and tail calls run forever.
///
/// Every cycle of calls passes a check. One through a call inside a loop
/// passes the loop's, because going round the cycle enters the function
/// again. One through a call whose target is unknown passes that call's. Any
/// other lies in one strongly connected component of the calls given here,
/// and going round it the functions' indices cannot always increase, so it
/// passes a call from a function to one of its own component with an index
/// no higher than its own.
pub(crate) fn checked(graph: &Calls) -> Vec<bool> {
    let component = components(graph);
    let mut checked = Vec::new();
    for function in 0..graph.ends.len() {
        let calls = graph.of(function).iter().map(|&callee| callee as usize);
        checked.extend(
            calls
                .filter(|&callee| may_close_a_cycle(function, callee))
                .map(|callee| component[callee] == component[function]),
        );
    }
    checked
}

/// Whether the call goes to an index no higher than its function's: the
/// others need no check, whatever the rest of the program does.
pub(crate) fn may_close_a_cycle(function: usize, callee: usize) -> bool {
    callee <= function
}

/// Each function's strongly connected component (Tarjan, without recursion).
fn components(graph: &Calls) -> Vec<u32> {
    const NONE: u32 = u32::MAX;
    let count = graph.ends.len();
    let mut order = vec![NONE; count];
    let mut low = vec![0u32; count];
    let mut component = vec![NONE; count];
    let mut stack: Vec<u32> = Vec::new();
    let mut work: Vec<(u32, u32)> = Vec::new();
    let mut next = 0;
    for root in 0..count {
        if order[root] != NONE {
            continue;
        }
        work.push((root as u32, 0));
        while let Some((function, at)) = work.last_mut() {
            let (f, position) = (*function as usize, *at as usize);
            if position == 0 {
                order[f] = next;
                low[f] = next;
                next += 1;
                stack.push(f as u32);
            }
            if let Some(&callee) = graph.of(f).get(position) {
                *at += 1;
                let c = callee as usize;
                if order[c] == NONE {
                    work.push((callee, 0));
                } else if component[c] == NONE {
                    low[f] = low[f].min(order[c]);
                }
                continue;
            }
            work.pop();
            if let Some(&(caller, _)) = work.last() {
                low[caller as usize] = low[caller as usize].min(low[f]);
            }
            if low[f] == order[f] {
                while let Some(member) = stack.pop() {
                    component[member as usize] = f as u32;
                    if member as usize == f {
                        break;
                    }
                }
            }
        }
    }
    component
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph(calls: &[&[u32]]) -> Calls {
        let mut graph = Calls::default();
        for callees in calls {
            graph.calls.extend_from_slice(callees);
            graph.ends.push(graph.calls.len() as u32);
        }
        graph
    }

    /// Whether every cycle passes a checked call: with those removed,
    /// repeatedly dropping functions that call nothing left drops them all.
    fn cut(graph: &Calls) -> bool {
        let mut checked = checked(graph).into_iter();
        // The calls that stay unchecked.
        let calls: Vec<Vec<usize>> = (0..graph.ends.len())
            .map(|f| {
                let calls = graph.of(f).iter().map(|&callee| callee as usize);
                calls
                    .filter(|&c| !may_close_a_cycle(f, c) || !checked.next().unwrap())
                    .collect()
            })
            .collect();
        assert_eq!(checked.next(), None);
        let mut gone = vec![false; graph.ends.len()];
        loop {
            let before = gone.iter().filter(|&&gone| gone).count();
            for f in 0..gone.len() {
                gone[f] = gone[f] || calls[f].iter().all(|&callee| gone[callee]);
            }
            let after = gone.iter().filter(|&&gone| gone).count();
            if after == before {
                return after == gone.len();
            }
        }
    }

    #[test]
    fn a_program_without_recursion_needs_no_check() {
        // Calls to lower indices are not cycles by themselves.
        assert_eq!(checked(&graph(&[&[], &[0], &[1, 0]])), [false; 3]);
    }

    #[test]
    fn self_and_mutual_recursion_are_checked_once_per_cycle() {
        assert_eq!(
            checked(&graph(&[&[0], &[2], &[1], &[0, 1]])),
            [true, true, false, false]
        );
    }

    #[test]
    fn every_cycle_of_random_graphs_is_cut() {
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut random = |bound: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % bound
        };
        for _ in 0..2000 {
            let count = 1 + random(12);
            let calls: Vec<Vec<u32>> = (0..count)
                .map(|_| (0..random(4)).map(|_| random(count) as u32).collect())
                .collect();
            let calls: Vec<&[u32]> = calls.iter().map(Vec::as_slice).collect();
            assert!(cut(&graph(&calls)), "{calls:?}");
        }
    }
}
