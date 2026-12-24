# Trials of Crab Actions in real sandboxes

These scripts run a real `crab-server` with stock Git, gVisor sandboxes and
S3-compatible storage. They produced the evidence in the description of
[#913](https://github.com/crabbuild/crab/pull/913). They are not part of that
pull request, because nobody has reviewed them for CI.

| Folder | Runs | Content |
| --- | --- | --- |
| `host/` | On the machine that builds, here a Mac | Start, build, sign, copy, storage, recovery trials |
| `guest/` | In a disposable Linux VM as `~/e2e-dir` | The trials and their workflows |
| `planner/` | On the machine that builds | Planner tests in seconds, without a server build |

```text
host/build.sh q10 ──► host/prepare.sh q10 ──► guest/lanes.sh q10 <commit> ──► ~/results/q10-*/log
   server, tests         sign, copy              every case, two at a time       ends with "exit 0"
```

`q10` is any name for a build. The scripts use it for files and logs.

## Try a build

This needs the VM that already exists on the shared Mac. For another machine,
see [Set up another machine](#set-up-another-machine).

1. Check out the commit to test, and put this folder into that checkout without
   committing it. `packages/ui/dist` must match the UI sources of the commit.

   ```sh
   git fetch origin claude/actions-handoff
   git restore --source FETCH_HEAD --worktree -- crates/crab-server/tests/actions/trials
   cd crates/crab-server/tests/actions/trials/host
   ```

   All following commands run in this folder.
2. Start the VM and its storage. The last line says `storage answers with status 403`.

   ```sh
   bash start.sh
   ```

3. Build and copy. The build took 35 to 55 minutes on a busy Mac, the rest two minutes.

   ```sh
   bash build.sh q10
   bash prepare.sh q10
   ```

4. Empty the storage and run all cases. This takes about 25 minutes.

   ```sh
   python3 s3.py clear
   ./vm.sh "nohup bash ~/e2e-dir/lanes.sh q10 $(git rev-parse HEAD) > /dev/null 2>&1 &"
   ./vm.sh 'cat ~/lanes-q10.log'
   ```

   Each line ends with the exit code of one group. `~/lanes-q10.done` appears last.
5. Run the two cases that need a job disk of 2 GiB. The script changes the
   settings of Docker and restores them.

   ```sh
   ./vm.sh "bash ~/e2e-dir/disk.sh q10-disk ~/server-q10 $(git rev-parse HEAD) disk versions"
   ```

6. Run the tests that need Linux and a sandbox.

   ```sh
   ./vm.sh 'bash ~/e2e-dir/linux-suite.sh ~/server-tests q10-suite'
   ./vm.sh 'cat ~/results/q10-suite/summary'
   ```

7. Run the failure and recovery trials. No other trial may run. The last line
   says `failed trials 0`.

   ```sh
   python3 recover.py q10 '~/server-q10' base rerun parallel worker worker-parallel \
     outage-recover outage-cancel outage-expire split-late split-cancel split-restart \
     partition startup-pressure
   ```

8. Upgrade from an older build. The VM still has `server-q9` of commit `2436c91f158`,
   signed until 2026-12-27. After that, first run `prepare.sh q9` in a checkout of
   that commit, and then `prepare.sh q10` again.

   ```sh
   ./vm.sh "bash ~/e2e-dir/upgrade.sh q10-upgrade q9 2436c91f158d58c3b5f2e29b685fc36160d6704e q10 $(git rev-parse HEAD) --base-caches"
   ```

   `--base-caches` expects that a pull request finds the cache of a push. Leave
   it out for a new build without that change.
9. Stop everything: `python3 s3.py stop`, then `(. ./env.sh; colima stop --profile qa)`.

For one case, name it: `./vm.sh "bash ~/e2e-dir/run.sh <label> ~/server-q10 <commit> wide"`.
Its log is `~/results/<label>/log`.

## Faster checks

These need no build for Linux. Run them in `host/`.

| Check | Command | Time |
| --- | --- | --- |
| Planner alone | `bash ../planner/run.sh plan::` | Less than a minute |
| Runner programs in a sandbox of the VM | `bash runner.sh` | 1 minute |
| Whole server library on the Mac | `bash suite.sh <label>` | 15 to 25 minutes to build, 10 to run |

The survey plans the workflows of other projects and lists why Crab refuses some:

```sh
SURVEY=/path/to/one:/path/to/two DEFS=/path/to/definitions \
  bash ../planner/run.sh survey --ignored --nocapture
```

`DEFS` is optional. Without it, every action of another repository counts as missing.
On the shared Mac, `$CRAB_TRIALS/defs` has the definitions for the projects in
`/Volumes/Workspace/Github`. With both, 44 of 265 workflows plan.

## Cases

| Case | Covers |
| --- | --- |
| `steps`, `language`, `inputs`, `context` | Conditions, outputs, time limits, matrices, inputs, event values |
| `locals`, `shared`, `scripts` | Composite actions, actions of other repositories, JavaScript actions |
| `wide` | Computed matrices, runner labels, the original `setup-node`, 48 steps, caches of the base branch |
| `versions` | Other Node.js versions from an approved server. Needs 2 GiB of job disk |
| `gate`, `concurrency`, `several`, `repositories` | Merge gate, groups, two workflows, two repositories |
| `caches`, `transfers`, `history`, `pins` | Caches, artifacts, `fetch-depth`, action pins |
| `crash`, `lasting`, `long`, `restart` | Lost jobs, long jobs, a job of over an hour, a server restart |
| `network`, `tools`, `disk` | Approved servers, an own runner image, a larger job disk |
| `operator`, `rotate`, `logs`, `boundaries` | Approvals that change, another executor, log text, isolation |

`flow.py` takes one change through a failing check, its fix, the merge and a
restart. `latency.py` measures `git push`. `--count` lists storage requests.

## Set up another machine

`$CRAB_TRIALS` names the folder with everything that is not in Git. The default
is `/Volumes/Workspace/CrabBuild/av`.

1. Create a disposable VM: Ubuntu 24.04, 6 CPUs, 14 GiB of memory, 20 GB of root
   disk, Docker 29 with the containerd image store, gVisor `20261207.4`.
   `colima start --profile qa` with `COLIMA_HOME=$CRAB_TRIALS` made this one.
2. Register `runsc` with `--overlay2=root:self,size=134217728` in the `docker`
   section of `$CRAB_TRIALS/qa/colima.yaml`.
3. Build the runner image `crab-runsc-probe` and the fence image `crab-probe-fence`.
   The plan shows [their content](../../../../../crab/docs/architecture/crab-actions-runner.md#live-linux-cellar-probe)
   and the [required options](../../../../../crab/docs/architecture/crab-actions-runner.md#offline-release-catalog-verification).
   Without `--provenance=false`, Cellar refuses the image. With an entrypoint,
   every job waits forever.
4. For the case `tools`, build `crab-own-tools` and `crab-own-root` from the two
   files in `guest/own-image/`. The server must refuse the second one.
5. Put the archives of [`inputs.sha256`](../inputs.sha256) and the two saved
   images (`runner.tar`, `fence.tar`) into `$CRAB_TRIALS/media` and `~/media`.
6. Create throwaway Ed25519 keys `release` and `installer` in `$CRAB_TRIALS/keys`.
   Set `RUNNER` and `FENCE` for `sign.sh` to the digests of your images.
7. Copy [`offline.nft`](../offline.nft) into the VM and run
   `python3 ~/e2e-dir/inputs.py` there. Load the firewall last, because it
   blocks every download.

## What to know

- Media are signed for three days and one commit. Run `prepare.sh` again after that.
- The cases `network` and `versions` use a local registry. Its test certificate
  ends on 2026-12-27. `python3 ~/e2e-dir/inputs.py` creates a new one.
- A server start can fail once within ten seconds of the last stop. The scripts retry.
- Storage lives on a RAM disk of 1 GiB, and each trial leaves about 30 MB.
  `python3 s3.py used` shows it, `python3 s3.py clear` empties it between trials.
- The firewall drops packets silently, so a probe of the internet hangs instead of failing.
- Never run `pkill -f` with a pattern that also matches your own shell.
- After a failure, look at `~/results/<label>/log` and the kept `~/trials/features-*`.
