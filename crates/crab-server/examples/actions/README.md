# Crab Actions smoke test

Use [smoke.yml](smoke.yml) to check that Crab Server runs a workflow on
the expected commit and transfers an artifact between two Linux jobs.
Neither job needs network access or secrets.

## Run locally with Lima

Use a trusted checkout on a private machine with Bash, Git, curl and
[Lima](https://lima-vm.io/) (tested with 2.3.1). The demo has no sign-in.
Anyone who can reach the local port can write to the demo repository.
Use only test data and keep the port private.

1. Allow 4 CPUs, 20 GiB of RAM, a 128 GiB sparse disk and internet access for
   downloads. From the repository root, run the following command.

   ```sh
   crates/crab-server/examples/actions/local.sh
   ```

   The launcher creates a fresh Ubuntu VM without host mounts. It builds
   Crab Server from committed `HEAD`, installs Docker and gVisor, starts
   private RustFS storage and signs approvals for the sample workflow.
   A cold build can take hours. To reuse a trusted Linux executable for
   the guest architecture, pass its path and full embedded Git revision
   as the two arguments to [local.sh](local.sh).
2. Expect four `Verified` lines for a push, a manual dispatch, its rerun
   and a pull request test merge. [The verifier](demo.py) checks both
   job logs, the ZIP digest and all three files on each attempt.
3. Open [Actions](http://127.0.0.1:19140/crab/actions-demo/actions) and
   inspect the runs. For another manual run, choose **smoke.yml → Run
   workflow** on `main`. The approvals expire after seven days.

Stop with `limactl stop crab-actions-demo` and resume with
`limactl start crab-actions-demo`. For startup errors, inspect the service
with `limactl shell --workdir / crab-actions-demo sudo journalctl -u crab-demo`.

To start over after a failed setup or expired approvals, stop the VM first.
**Deleting the VM destroys the demo repository, keys and run history.**
Run `limactl delete crab-actions-demo` and repeat step 1.

## Set up an existing Crab Server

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
