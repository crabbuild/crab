# Crab Actions smoke test

Use [smoke.yml](smoke.yml) to check that Crab Server runs a workflow on
the expected commit and transfers an artifact between two Linux jobs.
Neither job needs network access or secrets.

## Set up a test repository

1. Choose a Crab repository with `main` as its default branch. Use test data
   and allow only trusted writers to push code.
2. Copy [smoke.yml](smoke.yml) to `.github/workflows/smoke.yml` in that
   repository. Commit and push it to `main`.
3. Open **Actions → smoke.yml → Run workflow**. Choose **Manual dispatch**
   on `main` and select **Preview jobs**. Check that `verify` needs `build`.
4. Follow [executor enrollment](../../CELLAR.md#actions-executor-enrollment)
   to approve the manual plan for `refs/heads/main` and this workflow path.
   Include `Checkout verified` and `Artifact verified` in `log_lines` to make
   both messages visible. Without a matching approval, Crab can queue a
   manual run but cannot start its jobs.

## Verify a run

1. Select **Run workflow** to submit. Open the run and check that both
   jobs succeed. Look for the two approved messages in the job logs.
2. Download **run-proof.zip** within one day. Compare `commit.txt`,
   `event.txt` and `attempt.txt` with the run. The first manual run should
   record the selected commit, `workflow_dispatch` and `1`.
3. Choose **Re-run jobs**. Download the new archive and confirm the same
   commit and event with attempt `2`.

## Test automatic runs

[Preview](../../docs/checks.md#preview-a-push-or-pull-request) a push to
`main` and a pull request opening against `main`. Sign a separate
[combined approval](../../CELLAR.md#actions-executor-enrollment) for these
two plans. Keep the manual approval in place.

1. Push a README change to `main`. The push archive should contain the new
   commit ID.
2. Open a pull request from another branch in the same repository. Compare
   `commit.txt` with the [test merge](../../docs/checks.md#pull-request-openings)
   shown in the run.
