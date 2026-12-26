//! Changed table pages, compared with a set.
mod common;

use std::collections::{BTreeMap, BTreeSet};

use common::{CHANNEL, Random};
use process_runtime::{Forks, RANGES, Width};

fn pages(forks: &Forks, module: u32, owner: u32) -> Vec<u64> {
    (0..forks.changed_pages(module, owner)).map(|at| forks.changed_page(module, owner, at).unwrap()).collect()
}

fn forks() -> Forks {
    Forks::new(Width::W32, CHANNEL)
}

fn add(forks: &mut Forks, modules: impl IntoIterator<Item = u32>) {
    for id in modules {
        forks.add_module(common::module(id)).unwrap();
    }
}

#[test]
fn pages_are_listed_once_and_in_order() {
    let mut random = Random(2);
    for _ in 0..200 {
        let (mut forks, mut model) = (forks(), BTreeMap::<u32, BTreeSet<u64>>::new());
        for _ in 0..100 {
            let (owner, first, count) = (1 + random.below(3) as u32, random.below(200), random.below(6));
            forks.mark_table(0, owner, first, count).unwrap();
            model.entry(owner).or_default().extend(first..first + count);
        }
        for (owner, expected) in model {
            assert_eq!(pages(&forks, 0, owner), expected.into_iter().collect::<Vec<_>>());
        }
    }
}

#[test]
fn without_room_for_every_run_more_pages_are_saved_and_never_fewer() {
    let mut random = Random(3);
    for tables in [1, 2, 40, 200] {
        let (mut forks, mut model) = (forks(), BTreeMap::<u32, BTreeSet<u64>>::new());
        for _ in 0..1500 {
            let (owner, page) = (1 + random.below(tables) as u32, random.below(5000));
            forks.mark_table(0, owner, page, 1).unwrap();
            model.entry(owner).or_default().insert(page);
        }
        for (owner, expected) in model {
            let found = pages(&forks, 0, owner);
            assert!(found.is_sorted_by(|left, right| left < right));
            assert!(expected.iter().all(|page| found.binary_search(page).is_ok()));
            assert!(found[0] == *expected.first().unwrap() && found.last() == expected.last());
        }
    }
}

#[test]
fn the_nearest_runs_become_one() {
    let mut forks = forks();
    for at in 0..RANGES as u64 {
        forks.mark_table(0, 1, at * 10, 1).unwrap();
    }
    assert_eq!(forks.changed_pages(0, 1), RANGES as u32);
    forks.mark_table(0, 1, 52, 1).unwrap();
    assert_eq!(&pages(&forks, 0, 1)[5..9], [50, 51, 52, 60]);
    assert_eq!(forks.changed_pages(0, 1), RANGES as u32 + 2);
}

#[test]
fn modules_that_share_a_table_share_its_pages() {
    let mut forks = forks();
    add(&mut forks, 0..4);
    forks.mark_table(0, 1, 5, 1).unwrap();
    forks.mark_table(1, 2, 7, 1).unwrap();
    forks.share_table((1, 2), (0, 1)).unwrap();
    forks.share_table((2, 1), (0, 1)).unwrap();
    forks.mark_table(2, 1, 9, 2).unwrap();
    for (module, owner) in [(0, 1), (1, 2), (2, 1)] {
        assert_eq!(pages(&forks, module, owner), [5, 7, 9, 10]);
    }
    assert!(forks.saves_table(0, 1) && !forks.saves_table(1, 2) && !forks.saves_table(2, 1));
    // A table that nobody shares belongs to its module.
    assert!(forks.saves_table(3, 1));

    // The pages stay when the module that had them goes.
    forks.remove_module(0).unwrap();
    forks.set_saves_table(1, 2, true).unwrap();
    forks.mark_table(1, 2, 1, 1).unwrap();
    assert_eq!(pages(&forks, 2, 1), [1, 5, 7, 9, 10]);
    forks.remove_module(1).unwrap();
    assert_eq!(pages(&forks, 2, 1), [1, 5, 7, 9, 10]);
    forks.remove_module(2).unwrap();
    add(&mut forks, [2]);
    assert_eq!(forks.changed_pages(2, 1), 0);
}

/// Sharing and removing in any order, compared with sets.
#[test]
fn shared_tables_follow_a_model() {
    let mut random = Random(4);
    for _ in 0..80 {
        let mut forks = forks();
        add(&mut forks, 0..8);
        // For each module, its table's number; for each number, the pages.
        let mut names: BTreeMap<u32, u32> = (0..8).map(|id| (id, id)).collect();
        let mut model: BTreeMap<u32, BTreeSet<u64>> = BTreeMap::new();
        for _ in 0..40 {
            let live: Vec<_> = names.keys().copied().collect();
            let mut pick = || live[random.below(live.len() as u64) as usize];
            let (one, other) = (pick(), pick());
            match random.below(8) {
                0 if live.len() > 2 => {
                    forks.remove_module(one).unwrap();
                    names.remove(&one);
                }
                1 | 2 if one != other => {
                    forks.share_table((one, 1), (other, 1)).unwrap();
                    let (from, to) = (names[&one], names[&other]);
                    if from != to {
                        let pages = model.remove(&from).unwrap_or_default();
                        model.entry(to).or_default().extend(pages);
                        names.values_mut().filter(|table| **table == from).for_each(|table| *table = to);
                    }
                }
                _ => {
                    let page = random.below(50);
                    forks.mark_table(one, 1, page, 1).unwrap();
                    model.entry(names[&one]).or_default().insert(page);
                }
            }
            for (&id, table) in &names {
                let expected: Vec<_> = model.get(table).into_iter().flatten().copied().collect();
                assert_eq!(pages(&forks, id, 1), expected);
            }
        }
    }
}
