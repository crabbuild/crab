use super::*;

#[test]
fn serialize_deserialize_round_trip() {
    let summary = CommitGraphSummary {
        generation: 7,
        commits: vec![
            CommitEntry {
                oid: "abc123".to_string(),
                gen_number: 3,
                parents: vec!["def456".to_string()],
            },
            CommitEntry {
                oid: "def456".to_string(),
                gen_number: 2,
                parents: vec!["000000".to_string()],
            },
        ],
    };
    let json = serde_json::to_string(&summary).unwrap();
    let parsed: CommitGraphSummary = serde_json::from_str(&json).unwrap();

    assert_eq!(parsed.generation, 7);
    assert_eq!(parsed.commits.len(), 2);
    assert_eq!(parsed.commits[0].oid, "abc123");
    assert_eq!(parsed.commits[0].gen_number, 3);
    assert_eq!(parsed.commits[0].parents, vec!["def456"]);
    assert_eq!(parsed.commits[1].oid, "def456");
    assert_eq!(parsed.commits[1].parents, vec!["000000"]);
}

#[test]
fn empty_summary_round_trip() {
    let summary = CommitGraphSummary {
        generation: 0,
        commits: vec![],
    };
    let json = serde_json::to_string(&summary).unwrap();
    let parsed: CommitGraphSummary = serde_json::from_str(&json).unwrap();

    assert_eq!(parsed.generation, 0);
    assert!(parsed.commits.is_empty());
}

#[test]
fn commit_with_multiple_parents() {
    let entry = CommitEntry {
        oid: "merge01".to_string(),
        gen_number: 10,
        parents: vec!["parent_a".to_string(), "parent_b".to_string()],
    };
    let json = serde_json::to_string(&entry).unwrap();
    let parsed: CommitEntry = serde_json::from_str(&json).unwrap();

    assert_eq!(parsed.parents.len(), 2);
    assert_eq!(parsed.parents[0], "parent_a");
    assert_eq!(parsed.parents[1], "parent_b");
}

#[test]
fn root_commit_has_no_parents() {
    let entry = CommitEntry {
        oid: "root00".to_string(),
        gen_number: 0,
        parents: vec![],
    };
    let json = serde_json::to_string(&entry).unwrap();
    let parsed: CommitEntry = serde_json::from_str(&json).unwrap();

    assert!(parsed.parents.is_empty());
    assert_eq!(parsed.gen_number, 0);
}

#[test]
fn default_summary_is_empty_generation_zero() {
    let summary = CommitGraphSummary::default();
    assert_eq!(summary.generation, 0);
    assert!(summary.commits.is_empty());
}

#[test]
fn append_commits_adds_new_and_bumps_generation() {
    let mut summary = CommitGraphSummary::default();
    let commits = vec![
        CommitEntry {
            oid: "aaa".to_string(),
            gen_number: 1,
            parents: vec![],
        },
        CommitEntry {
            oid: "bbb".to_string(),
            gen_number: 2,
            parents: vec!["aaa".to_string()],
        },
    ];

    summary.append_commits(&commits);

    assert_eq!(summary.generation, 1);
    assert_eq!(summary.commits.len(), 2);
    assert_eq!(summary.commits[0].oid, "aaa");
    assert_eq!(summary.commits[1].oid, "bbb");
}

#[test]
fn append_commits_deduplicates_existing_oids() {
    let mut summary = CommitGraphSummary {
        generation: 5,
        commits: vec![CommitEntry {
            oid: "aaa".to_string(),
            gen_number: 1,
            parents: vec![],
        }],
    };

    let new_commits = vec![
        CommitEntry {
            oid: "aaa".to_string(),
            gen_number: 1,
            parents: vec![],
        },
        CommitEntry {
            oid: "bbb".to_string(),
            gen_number: 2,
            parents: vec!["aaa".to_string()],
        },
    ];

    summary.append_commits(&new_commits);

    assert_eq!(summary.generation, 6);
    assert_eq!(summary.commits.len(), 2);
    assert_eq!(summary.commits[0].oid, "aaa");
    assert_eq!(summary.commits[1].oid, "bbb");
}

#[test]
fn append_commits_deduplicates_overlapping_multi_ref_histories() {
    let mut summary = CommitGraphSummary {
        generation: 1,
        commits: vec![CommitEntry {
            oid: "root".to_owned(),
            gen_number: 0,
            parents: vec![],
        }],
    };
    let branch_history = vec![
        CommitEntry {
            oid: "tip".to_owned(),
            gen_number: 0,
            parents: vec!["parent".to_owned()],
        },
        CommitEntry {
            oid: "parent".to_owned(),
            gen_number: 0,
            parents: vec!["root".to_owned()],
        },
    ];
    let mut overlapping_histories = branch_history.clone();
    overlapping_histories.extend(branch_history);

    summary.append_commits(&overlapping_histories);

    let unique: HashSet<&str> = summary
        .commits
        .iter()
        .map(|entry| entry.oid.as_str())
        .collect();
    assert_eq!(summary.commits.len(), 3);
    assert_eq!(unique.len(), summary.commits.len());
}

#[test]
fn append_commits_preserves_incremental_generation_numbers() {
    let mut summary = CommitGraphSummary {
        generation: 7,
        commits: vec![
            CommitEntry {
                oid: "existing-parent".to_owned(),
                gen_number: 1_600,
                parents: vec!["compacted-parent".to_owned()],
            },
            CommitEntry {
                oid: "existing-tip".to_owned(),
                gen_number: 1,
                parents: vec!["existing-parent".to_owned()],
            },
        ],
    };
    let new_commits = vec![
        CommitEntry {
            oid: "new-tip".to_owned(),
            gen_number: 1,
            parents: vec!["new-parent".to_owned()],
        },
        CommitEntry {
            oid: "new-parent".to_owned(),
            gen_number: 0,
            parents: vec!["existing-tip".to_owned()],
        },
    ];

    summary.append_commits(&new_commits);

    let by_oid: HashMap<&str, &CommitEntry> = summary
        .commits
        .iter()
        .map(|entry| (entry.oid.as_str(), entry))
        .collect();
    assert_eq!(by_oid["existing-tip"].gen_number, 1_601);
    assert_eq!(by_oid["new-parent"].gen_number, 1_602);
    assert_eq!(by_oid["new-tip"].gen_number, 1_603);
}

#[test]
fn append_limit_bounds_history_over_ten_thousand_commits() {
    let mut summary = CommitGraphSummary::default();
    let commits = (0..=CommitGraphSummary::DEFAULT_MAX_COMMITS)
        .map(|index| CommitEntry {
            oid: format!("commit-{index:05}"),
            gen_number: index as u64,
            parents: (index > 0)
                .then(|| format!("commit-{:05}", index - 1))
                .into_iter()
                .collect(),
        })
        .collect::<Vec<_>>();

    summary.append_commits_with_limit(&commits, CommitGraphSummary::DEFAULT_MAX_COMMITS);

    let unique: HashSet<&str> = summary
        .commits
        .iter()
        .map(|entry| entry.oid.as_str())
        .collect();
    assert_eq!(
        summary.commits.len(),
        CommitGraphSummary::DEFAULT_MAX_COMMITS
    );
    assert_eq!(unique.len(), summary.commits.len());
    assert!(
        summary
            .commits
            .iter()
            .any(|entry| entry.oid == "commit-10000")
    );
    assert!(
        !summary
            .commits
            .iter()
            .any(|entry| entry.oid == "commit-00000")
    );
}

#[test]
fn append_empty_commits_still_bumps_generation() {
    let mut summary = CommitGraphSummary {
        generation: 3,
        commits: vec![],
    };

    summary.append_commits(&[]);

    assert_eq!(summary.generation, 4);
    assert!(summary.commits.is_empty());
}

#[test]
fn fill_generation_numbers_linear_history() {
    // A → B → C → D (D is tip). BFS yields D, C, B, A.
    let mut entries = vec![
        CommitEntry {
            oid: "D".to_string(),
            gen_number: 0,
            parents: vec!["C".to_string()],
        },
        CommitEntry {
            oid: "C".to_string(),
            gen_number: 0,
            parents: vec!["B".to_string()],
        },
        CommitEntry {
            oid: "B".to_string(),
            gen_number: 0,
            parents: vec!["A".to_string()],
        },
        CommitEntry {
            oid: "A".to_string(),
            gen_number: 0,
            parents: vec![],
        },
    ];

    fill_generation_numbers(&mut entries);

    let by_oid: HashMap<&str, &CommitEntry> = entries.iter().map(|e| (e.oid.as_str(), e)).collect();
    assert_eq!(by_oid["A"].gen_number, 0);
    assert_eq!(by_oid["B"].gen_number, 1);
    assert_eq!(by_oid["C"].gen_number, 2);
    assert_eq!(by_oid["D"].gen_number, 3);
}

#[test]
fn fill_generation_numbers_merge_history() {
    //   A
    //  / \
    // B   C
    //  \ /
    //   D (merge)
    let mut entries = vec![
        CommitEntry {
            oid: "D".to_string(),
            gen_number: 0,
            parents: vec!["B".to_string(), "C".to_string()],
        },
        CommitEntry {
            oid: "C".to_string(),
            gen_number: 0,
            parents: vec!["A".to_string()],
        },
        CommitEntry {
            oid: "B".to_string(),
            gen_number: 0,
            parents: vec!["A".to_string()],
        },
        CommitEntry {
            oid: "A".to_string(),
            gen_number: 0,
            parents: vec![],
        },
    ];

    fill_generation_numbers(&mut entries);

    let by_oid: HashMap<&str, &CommitEntry> = entries.iter().map(|e| (e.oid.as_str(), e)).collect();
    assert_eq!(by_oid["A"].gen_number, 0);
    assert_eq!(by_oid["B"].gen_number, 1);
    assert_eq!(by_oid["C"].gen_number, 1);
    assert_eq!(by_oid["D"].gen_number, 2);
}

#[test]
fn fill_generation_numbers_parents_outside_window() {
    // Only B and C are in the window; A is outside (e.g., already pushed).
    // C's parent A is not in the entries list.
    let mut entries = vec![
        CommitEntry {
            oid: "C".to_string(),
            gen_number: 0,
            parents: vec!["B".to_string()],
        },
        CommitEntry {
            oid: "B".to_string(),
            gen_number: 0,
            parents: vec!["A".to_string()], // A not in window
        },
    ];

    fill_generation_numbers(&mut entries);

    // B's in-window parents is empty; it becomes a topo root with gen 1
    // (because it has at least one parent, just outside the window).
    // C then gets gen 2.
    let by_oid: HashMap<&str, &CommitEntry> = entries.iter().map(|e| (e.oid.as_str(), e)).collect();
    assert_eq!(by_oid["B"].gen_number, 1);
    assert_eq!(by_oid["C"].gen_number, 2);
}

#[test]
fn fill_generation_numbers_empty_is_noop() {
    let mut entries: Vec<CommitEntry> = Vec::new();
    fill_generation_numbers(&mut entries);
    assert!(entries.is_empty());
}

// --- is_ancestor tests ---

/// Helper: build a summary from (oid, parents) pairs.
fn summary_from(entries: Vec<(&str, Vec<&str>)>) -> CommitGraphSummary {
    CommitGraphSummary {
        generation: 1,
        commits: entries
            .into_iter()
            .map(|(oid, parents)| CommitEntry {
                oid: oid.to_owned(),
                gen_number: 0,
                parents: parents.into_iter().map(str::to_owned).collect(),
            })
            .collect(),
    }
}

#[test]
fn is_ancestor_same_sha_is_trivially_true() {
    let s = summary_from(vec![]);
    assert!(s.is_ancestor("abc", "abc", 1000));
}

#[test]
fn is_ancestor_zero_window_returns_false() {
    let s = summary_from(vec![("B", vec!["A"]), ("A", vec![])]);
    assert!(!s.is_ancestor("A", "B", 0));
}

#[test]
fn is_ancestor_linear_history_finds_ancestor() {
    // A → B → C (C is tip)
    let s = summary_from(vec![("C", vec!["B"]), ("B", vec!["A"]), ("A", vec![])]);
    assert!(s.is_ancestor("A", "C", 1000));
    assert!(s.is_ancestor("B", "C", 1000));
}

#[test]
fn is_ancestor_rejects_when_new_not_descendant() {
    // Divergent: A → B, A → C. B and C are siblings.
    let s = summary_from(vec![("B", vec!["A"]), ("C", vec!["A"]), ("A", vec![])]);
    assert!(!s.is_ancestor("B", "C", 1000));
}

#[test]
fn is_ancestor_walks_merge_commit_parents() {
    // A → B, A → C, B+C → D
    let s = summary_from(vec![
        ("D", vec!["B", "C"]),
        ("B", vec!["A"]),
        ("C", vec!["A"]),
        ("A", vec![]),
    ]);
    assert!(s.is_ancestor("B", "D", 1000));
    assert!(s.is_ancestor("C", "D", 1000));
    assert!(s.is_ancestor("A", "D", 1000));
}

#[test]
fn is_ancestor_window_exhausted_returns_false() {
    // A → B → C → D → E. Old = A, new = E, window = 2 → walks E,
    // D but exceeds the bound before finding A. Expected false
    // (conservative "unknown").
    let s = summary_from(vec![
        ("E", vec!["D"]),
        ("D", vec!["C"]),
        ("C", vec!["B"]),
        ("B", vec!["A"]),
        ("A", vec![]),
    ]);
    assert!(!s.is_ancestor("A", "E", 2));
}

#[test]
fn is_ancestor_unknown_new_returns_false() {
    // `new` not in summary: first pop visits `new` which has no
    // parents recorded. Walk exhausts without finding `old`.
    let s = summary_from(vec![("A", vec![])]);
    assert!(!s.is_ancestor("A", "UNKNOWN", 1000));
}

#[test]
fn is_ancestor_walks_up_to_the_window_bound() {
    // A → B → C. Window = 3 is exactly enough to visit C, B, A.
    let s = summary_from(vec![("C", vec!["B"]), ("B", vec!["A"]), ("A", vec![])]);
    assert!(s.is_ancestor("A", "C", 3));
}
