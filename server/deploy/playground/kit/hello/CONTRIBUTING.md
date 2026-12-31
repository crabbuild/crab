# Review the field notes

One row represents one visit to a station. Counts must be whole, non-negative numbers. A return visit can include the same animal.

## Resolve two estimates

After merging `sample`, compare `second-count` into `main`. Both observers added the same station with different counts. The station log confirms **four**, including a crab under the jetty.

In a disposable clone with a clean working tree, run:

```sh
git switch -c reconcile origin/main
git merge origin/second-count
```

Git should stop at a conflict in `observations.csv`. Replace the marked block with one `Lagoon,4` line. Then run:

```sh
python3 analyze.py
git add observations.csv
git commit -m "Reconcile the Lagoon count with the station log"
```

Expect **23**. Inspect both parents with `git log --graph --oneline`. Use the tag `morning-v1` to revisit the original 19.
