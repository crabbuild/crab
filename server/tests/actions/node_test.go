package actions

import (
	_ "embed"
	"net/http"
	"net/http/cgi"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"strings"
	"testing"
)

//go:embed node.yml
var nodeWorkflow string

//go:embed node-pinned.yml
var pinnedWorkflow string

//go:embed inputs.sha256
var inputs string

func TestNodeWorkflow(t *testing.T) {
	// Bind only the two archive revisions verified by the installer. A workflow
	// cannot supply its own mapping from an arbitrary SHA to the v4 archive.
	archive := regexp.MustCompile(`(?m)^[0-9a-f]{64}  (checkout|setup-node)-([0-9a-f]{40})\.tar\.gz$`)
	// Probe the local Git config by name only. Exit 1 means absent.
	// Keep the unchanged event fixtures and their commit IDs intact.
	withCheck := func(options, expected string) string {
		const checkout = "uses: actions/checkout@v4"
		step := checkout + options + `
      - run: |
          status=0
          git config --local --name-only --get-regexp '^http\..*\.extraheader$' >/dev/null || status=$?
          test "$status" = ` + expected
		return strings.Replace(nodeWorkflow, checkout, step, 1)
	}
	// A nested checkout must leave files produced by earlier steps in place.
	nested := strings.Replace(nodeWorkflow, "      - uses: actions/checkout@v4", `      - run: test ! -e packages/web && touch keep
      - uses: actions/checkout@v4
        with:
          path: packages/web
          persist-credentials: false
      - run: test -f keep && test ! -e .git && test -d packages/web/.git`, 1)
	nested = strings.ReplaceAll(nested, "      - run: npm ", "      - working-directory: packages/web\n        run: npm ")
	for _, tc := range []struct{ name, source, result string }{
		{"branch_moved", nodeWorkflow, "success"},
		{"broken_test", nodeWorkflow, "failure"},
		{"default_persistence", withCheck("", "0"), "success"},
		{"no_persistence", withCheck("\n        with:\n          persist-credentials: false", "1"), "success"},
		{"nested_checkout", nested, "success"},
		{"pinned", pinnedWorkflow, "success"},
		{"missing_pin", pinnedWorkflow, "failure"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			origin, head, broken := serveNodeProject(t, tc.source)
			if tc.name == "broken_test" {
				head = broken
			}
			actions := make(map[string]string)
			var missing string
			for _, match := range archive.FindAllStringSubmatch(inputs, -1) {
				name, sha := match[1], match[2]
				key := "actions/" + name + "@"
				actions[key+"v4"] = "/probe/" + name
				if tc.name == "missing_pin" && name == "checkout" {
					missing = key + sha
					continue
				}
				actions[key+sha] = "/probe/" + name
			}
			effects := filepath.Join(t.TempDir(), "effects")
			rc, miss := assignedJob(t, tc.source, "test", head, effects, actions)
			rc.Config.ActionCacheDir = "/probe/cache"
			rc.Config.Env["GITHUB_SERVER_URL"] = origin
			rc.Config.Token = "fixture-only"
			err := execute(t, rc)
			if rc.Run.Job().Result != tc.result || miss.requested != missing || (err != nil && tc.result == "success") {
				t.Fatalf("result=%q missing=%q err=%v", rc.Run.Job().Result, miss.requested, err)
			}
			if missing != "" {
				if _, statErr := os.Stat(effects); err == nil || !os.IsNotExist(statErr) {
					t.Fatalf("expected refusal before npm, err=%v stat=%v", err, statErr)
				}
				return
			}
			got, err := os.ReadFile(effects)
			if err != nil {
				t.Fatal(err)
			}
			workspace := rc.JobContainer.ToContainerPath(rc.Config.Workdir)
			if _, err := os.Stat(workspace); !os.IsNotExist(err) {
				t.Fatalf("expected job workspace removal, stat=%v", err)
			}
			want := "ci v22.24.0\ntest " + head + " v22.24.0\n"
			if string(got) != want {
				t.Fatalf("effects=%q, want %q", got, want)
			}
			t.Logf("result=%s effects=%q", tc.result, got)
		})
	}
}

// A stock Git smart HTTP endpoint keeps the runner independent of server
// authorization work. Only a real fetch can put the test script in the job.
func serveNodeProject(t *testing.T, source string) (origin, passing, broken string) {
	t.Helper()
	root := t.TempDir()
	repo := filepath.Join(root, "fixture/project")
	files := map[string]string{
		".github/workflows/ci.yml": source,
		"package.json":             `{"name":"fixture","version":"1.0.0","scripts":{"postinstall":"node check.js ci","test":"node check.js test"}}`,
		"package-lock.json":        `{"name":"fixture","version":"1.0.0","lockfileVersion":3,"packages":{"":{"name":"fixture","version":"1.0.0","hasInstallScript":true}}}`,
		"check.js": `const fs = require("node:fs")
const sha = require("node:child_process").execFileSync("git", ["rev-parse", "HEAD"], {encoding:"utf8"}).trim()
const step = process.argv[2] === "ci" ? "ci" : "test " + sha
fs.appendFileSync(process.env.EFFECTS, step + " " + process.version + "\n")
if (process.argv[2] === "test" && fs.existsSync("broken")) process.exitCode = 1`,
	}
	for name, body := range files {
		file := filepath.Join(repo, name)
		if err := os.MkdirAll(filepath.Dir(file), 0700); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(file, []byte(body), 0600); err != nil {
			t.Fatal(err)
		}
	}
	git := func(args ...string) string {
		t.Helper()
		cmd := exec.CommandContext(t.Context(), "git", args...)
		cmd.Dir = repo
		cmd.Env = append(os.Environ(), "GIT_AUTHOR_DATE=2026-01-01T00:00:00Z", "GIT_COMMITTER_DATE=2026-01-01T00:00:00Z")
		out, err := cmd.CombinedOutput()
		if err != nil {
			t.Fatalf("git %s: %v: %s", args[0], err, out)
		}
		return strings.TrimSpace(string(out))
	}
	git("init", "-b", "main")
	git("add", ".")
	commit := func(message string) string {
		git("-c", "user.name=Fixture", "-c", "user.email=ci@example.invalid", "commit", "-m", message)
		return git("rev-parse", "HEAD")
	}
	// Move main before either event runs. A branch checkout would test the
	// broken revision twice and could never satisfy the first event.
	passing = commit("Node CI")
	if err := os.WriteFile(filepath.Join(repo, "broken"), nil, 0600); err != nil {
		t.Fatal(err)
	}
	git("add", "broken")
	broken = commit("Break test")
	backend := &cgi.Handler{
		Path: filepath.Join(git("--exec-path"), "git-http-backend"),
		Env:  []string{"GIT_PROJECT_ROOT=" + root, "GIT_HTTP_EXPORT_ALL=1"},
	}
	mux := http.NewServeMux()
	mux.Handle("GET /fixture/project/info/refs", backend)
	mux.Handle("POST /fixture/project/git-upload-pack", backend)
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Header.Get("Git-Protocol") != "version=2" {
			t.Error("checkout requires Git protocol v2")
			w.WriteHeader(http.StatusBadRequest)
			return
		}
		if r.Header.Get("Authorization") == "" {
			w.WriteHeader(http.StatusUnauthorized)
			return
		}
		mux.ServeHTTP(w, r)
	}))
	t.Cleanup(server.Close)
	return server.URL, passing, broken
}
