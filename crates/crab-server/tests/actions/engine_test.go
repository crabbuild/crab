// Linux-only qualification of act's job executor against fixed, embedded inputs.
// Run in an isolated process environment. Host mode inherits the entire environment.
package actions

import (
	"context"
	_ "embed"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/nektos/act/pkg/common"
	"github.com/nektos/act/pkg/model"
	"github.com/nektos/act/pkg/runner"
)

//go:embed workflow.yml
var workflow string

//go:embed action.yml
var action []byte

// LocalRepositoryCache calls its parent on a miss. The default Git cache can
// contact the upstream even in offline mode, so no Git client belongs here.
type unavailable struct {
	requested string
}

func (u *unavailable) Fetch(_ context.Context, key, _, ref, _ string) (string, error) {
	u.requested = key + "@" + ref
	return "", errors.New("action absent from bundle")
}

func (*unavailable) GetTarArchive(context.Context, string, string, string) (io.ReadCloser, error) {
	return nil, errors.New("archive absent from bundle")
}

func TestAssignedJob(t *testing.T) {
	for _, tc := range []struct {
		name, upstream, variant, result, effects, missing string
	}{
		{"bundled", "success", "second", "success", "captured second\nfinished second\n", ""},
		{"step_failed", "success", "first", "failure", "captured first\n", ""},
		{"absent", "success", "second", "failure", "", "fixture/record@v1"},
		{"failed_dependency", "failure", "second", "skipped", "", ""},
	} {
		t.Run(tc.name, func(t *testing.T) {
			// act removes its private workspace at job completion. Keep one
			// observable sink outside it, still within the isolated test.
			effects := filepath.Join(t.TempDir(), "effects")
			actions := map[string]string{}
			if tc.missing == "" {
				dir := t.TempDir()
				if err := os.WriteFile(filepath.Join(dir, "action.yml"), action, 0600); err != nil {
					t.Fatal(err)
				}
				actions["fixture/record@v1"] = dir
			}

			rc, miss := assignedJob(t, workflow, "test", "0123456789012345678901234567890123456789", effects, actions)
			rc.Matrix = map[string]any{"variant": tc.variant}
			// Supply a completed dependency, as the scheduler would. Its step
			// writes a different value if the engine ever executes it again.
			prepare := rc.Run.Workflow.Jobs["prepare"]
			prepare.Result = tc.upstream
			prepare.Outputs = map[string]string{"value": "captured"}
			executionErr := execute(t, rc)
			if rc.Run.Job().Result != tc.result || miss.requested != tc.missing || (executionErr != nil && tc.result != "failure") {
				t.Fatalf("result=%q missing=%q err=%v", rc.Run.Job().Result, miss.requested, executionErr)
			}
			got, err := os.ReadFile(effects)
			if err != nil && !errors.Is(err, os.ErrNotExist) {
				t.Fatal(err)
			}
			if string(got) != tc.effects {
				t.Fatalf("effects=%q, want %q", got, tc.effects)
			}
			t.Logf("result=%s missing=%q effects=%q executionErr=%v", tc.result, miss.requested, got, executionErr)
		})
	}
}

func TestUnsupportedPlatform(t *testing.T) {
	source, err := os.ReadFile("workflow-native.yml")
	if err != nil {
		t.Fatal(err)
	}
	w, err := model.ReadWorkflow(strings.NewReader(string(source)), true)
	if err != nil {
		t.Fatal(err)
	}
	legs, err := w.Jobs["native"].GetMatrixes()
	if err != nil {
		t.Fatal(err)
	}
	want := map[string]bool{"ubuntu-latest": true, "macos-15": true, "windows-2022": true}
	for _, leg := range legs {
		label, _ := leg["os"].(string)
		if !want[label] {
			t.Fatalf("unexpected matrix leg %v", leg)
		}
		delete(want, label)
		if label == "ubuntu-latest" {
			continue
		}
		t.Run(label, func(t *testing.T) {
			// act resolves RawRunsOn in place. Each assignment needs fresh workflow bytes.
			rc, miss := assignedJob(t, string(source), "native", "0123456789012345678901234567890123456789", "", nil)
			rc.Matrix = leg
			err := execute(t, rc)
			job := rc.Run.Job()
			if labels := job.RunsOn(); len(labels) != 1 || labels[0] != label {
				t.Fatalf("runs-on=%v, want %s", labels, label)
			}
			// An unmapped platform returns without setting even a skipped result.
			if err != nil || job.Result != "" || miss.requested != "" || len(rc.StepResults) != 0 {
				t.Fatalf("result=%q missing=%q steps=%d err=%v", job.Result, miss.requested, len(rc.StepResults), err)
			}
			t.Logf("result=%q steps=%d executionErr=%v", job.Result, len(rc.StepResults), err)
		})
	}
	if len(want) != 0 {
		t.Fatalf("missing matrix legs %v", want)
	}
}

func assignedJob(t *testing.T, source, job, head, effects string, actions map[string]string) (*runner.RunContext, *unavailable) {
	t.Helper()
	w, err := model.ReadWorkflow(strings.NewReader(source), true)
	if err != nil {
		t.Fatal(err)
	}
	miss := &unavailable{}
	bundle := &runner.LocalRepositoryCache{
		LocalRepositories: actions,
		CacheDirCache:     map[string]string{},
		Parent:            miss,
	}
	// The plan executor expands matrices and PlanJob includes needs.
	// RunContext accepts one selected leg while retaining the graph for expressions.
	rc := &runner.RunContext{
		Config: &runner.Config{
			Workdir:        t.TempDir(),
			ActionCacheDir: t.TempDir(),
			ActionCache:    bundle,
			EventName:      "push",
			GitHubInstance: "crab.invalid",
			AutoRemove:     true,
			NoSkipCheckout: true,
			Env: map[string]string{
				"EFFECTS":           effects,
				"GITHUB_REPOSITORY": "fixture/project",
			},
			Platforms: map[string]string{"ubuntu-latest": common.HostPlatformImage},
		},
		Run:  &model.Run{Workflow: w, JobID: job},
		Name: job, JobName: job,
		EventJSON:   fmt.Sprintf(`{"ref":"refs/heads/main","deleted":false,"after":%q}`, head),
		StepResults: make(map[string]*model.StepResult),
	}

	return rc, miss
}

func execute(t *testing.T, rc *runner.RunContext) error {
	t.Helper()
	ctx := runner.WithJobLogger(t.Context(), rc.Run.JobID, rc.Name, rc.Config, &rc.Masks, rc.Matrix)
	ctx = common.WithJobErrorContainer(ctx)
	rc.ExprEval = rc.NewExpressionEvaluator(ctx)
	execute, err := rc.Executor()
	if err != nil {
		t.Fatal(err)
	}
	return execute(ctx)
}
