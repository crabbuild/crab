# Welcome to Crab

**Blue Planet · 01 / Field notebook**

Two stations have checked in. One is missing. Can you finish the morning survey?

| Station | Morning sightings |
| --- | ---: |
| Harbour | 12 |
| Reef | 7 |
| Lagoon | Awaiting review |

## Your first contribution

1. Open [observations.csv](observations.csv) on `main`. The two records total **19**.
2. Open an issue called **Check the missing station**. Describe which row is absent.
3. Switch to `sample`. Find **Include the lagoon observation** in the history. Check that the only addition is `Lagoon,4`.
4. Compare `sample` into `main`, create a pull request and merge it. Refresh the CSV on `main`. Expect **3 rows and 23 sightings**.

## Go further

- Run `python3 analyze.py` in a clone. Try `python3 -m unittest` to check the counting rules.
- [Resolve a disagreement](CONTRIBUTING.md) using the second observer's branch.
- Continue in **datasets** under the same owner. Does the busiest station change in the evening?
