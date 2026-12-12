package client

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"sync/atomic"
	"testing"
)

// fixtureDir is where the server's golden wire fixtures are: testdata/api in the published
// repository, which export.sh copies them into, or metor-ci-types' own copy in the monorepo.
func fixtureDir() string {
	if _, err := os.Stat(filepath.Join("testdata", "api")); err == nil {
		return filepath.Join("testdata", "api")
	}
	return filepath.Join("..", "..", "..", "crates", "metor-ci-types", "tests", "fixtures", "api")
}

// readFixture reads one golden wire fixture, so decoding is checked against what the server
// actually sends.
func readFixture(t *testing.T, rel string) []byte {
	t.Helper()
	p := filepath.Join(fixtureDir(), rel)
	b, err := os.ReadFile(p)
	if err != nil {
		t.Fatalf("read fixture %s: %v", p, err)
	}
	return b
}

func TestGoldenFixturesDecode(t *testing.T) {
	t.Run("project", func(t *testing.T) {
		var p Project
		if err := json.Unmarshal(readFixture(t, "objects/project.json"), &p); err != nil {
			t.Fatal(err)
		}
		if p.ID != 12 || p.Name != "ci" || p.Version != 2210 {
			t.Fatalf("unexpected project: %+v", p)
		}
		if len(p.IDTokenSub) != 4 || p.IDTokenSub[3] != "run_args.branch" {
			t.Fatalf("unexpected id_token_sub: %+v", p.IDTokenSub)
		}
	})

	t.Run("queue", func(t *testing.T) {
		var q Queue
		if err := json.Unmarshal(readFixture(t, "objects/queue.json"), &q); err != nil {
			t.Fatal(err)
		}
		if q.ID != 12 || q.Name != "bench-1" || q.Concurrency != 1 || q.Derived.Waiting != 2 {
			t.Fatalf("unexpected queue: %+v", q)
		}
		if len(q.Active) != 1 || q.Active[0] != 43 {
			t.Fatalf("unexpected active: %+v", q.Active)
		}
		if len(q.Entries) == 0 {
			t.Fatalf("expected raw entries preserved")
		}
	})

	t.Run("spec", func(t *testing.T) {
		var s JobSpec
		if err := json.Unmarshal(readFixture(t, "objects/spec.json"), &s); err != nil {
			t.Fatal(err)
		}
		if s.ID != 7 || s.Name != "release" || s.Revision != 3 || len(s.Inputs) != 1 {
			t.Fatalf("unexpected spec: %+v", s)
		}
		if s.Project == nil || *s.Project != 1 {
			t.Fatalf("unexpected project: %v", s.Project)
		}
	})

	t.Run("webhook", func(t *testing.T) {
		var w Webhook
		if err := json.Unmarshal(readFixture(t, "objects/webhook.json"), &w); err != nil {
			t.Fatal(err)
		}
		if w.ID != 15 || w.Spec != 4 || w.Verify.Kind != "github" || !w.Derived.SecretSet {
			t.Fatalf("unexpected webhook: %+v", w)
		}
		if w.SecretSetAt == nil {
			t.Fatalf("expected secret_set_at")
		}
	})

	t.Run("identity_provider", func(t *testing.T) {
		var p IdentityProvider
		if err := json.Unmarshal(readFixture(t, "objects/identity_provider.json"), &p); err != nil {
			t.Fatal(err)
		}
		if p.ID != 21 || p.Kind != "entra" || p.Tenant == nil || !p.Enabled || !p.Derived.SecretSet {
			t.Fatalf("unexpected provider: %+v", p)
		}
		if p.DefaultGrant == nil || len(p.DefaultGrant.Rights) != 1 {
			t.Fatalf("unexpected default_grant: %+v", p.DefaultGrant)
		}
	})

	t.Run("role_binding", func(t *testing.T) {
		var b RoleBinding
		if err := json.Unmarshal(readFixture(t, "objects/role_binding.json"), &b); err != nil {
			t.Fatal(err)
		}
		if b.ID != 22 || b.Provider != 21 || b.Subject.Kind != "group" || len(b.Grant.Rights) != 2 {
			t.Fatalf("unexpected role_binding: %+v", b)
		}
	})

	t.Run("server_info", func(t *testing.T) {
		var info ServerInfo
		if err := json.Unmarshal(readFixture(t, "info/server_info.json"), &info); err != nil {
			t.Fatal(err)
		}
		if info.APIVersion != 1 || info.PublicURL == nil || *info.PublicURL != "https://ci.example.com" {
			t.Fatalf("unexpected server_info: %+v", info)
		}
	})

	t.Run("openid_configuration", func(t *testing.T) {
		var cfg OpenIDConfiguration
		if err := json.Unmarshal(readFixture(t, "info/openid_configuration.json"), &cfg); err != nil {
			t.Fatal(err)
		}
		if cfg.Issuer != "https://ci.example.com" || len(cfg.ClaimsSupported) == 0 {
			t.Fatalf("unexpected openid_configuration: %+v", cfg)
		}
	})

	t.Run("validation_error", func(t *testing.T) {
		var apiErr APIError
		if err := json.Unmarshal(readFixture(t, "errors/validation_two_violations.json"), &apiErr); err != nil {
			t.Fatal(err)
		}
		if apiErr.Code != "MCI-1007" || len(apiErr.Violations()) != 2 {
			t.Fatalf("unexpected validation error: %+v", apiErr)
		}
	})
}

func TestUpdateQueueRetriesVersionConflictAndPreservesRuntimeState(t *testing.T) {
	var puts atomic.Int32
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Header.Get("Authorization") != "Bearer test-tok" {
			t.Errorf("missing bearer token: %q", r.Header.Get("Authorization"))
		}
		switch r.Method {
		case http.MethodGet:
			_, _ = w.Write([]byte(`{
				"id": 12, "name": "bench-1", "version": 10,
				"created_at": "2026-12-01T00:00:00Z", "updated_at": "2026-12-01T00:00:00Z",
				"derived": {"waiting": 0}, "concurrency": 1, "paused": false,
				"entries": [], "active": [43]
			}`))
		case http.MethodPut:
			n := puts.Add(1)
			var body PutQueue
			if err := json.NewDecoder(r.Body).Decode(&body); err != nil {
				t.Fatalf("decode put: %v", err)
			}
			if n == 1 {
				if r.Header.Get("If-Match") != `"10"` || body.Version != 10 {
					t.Errorf("attempt 1 wrong version/etag: %q / %d", r.Header.Get("If-Match"), body.Version)
				}
				w.WriteHeader(http.StatusConflict)
				_, _ = w.Write([]byte(`{
					"code": "MCI-3005", "name": "version_conflict", "message": "stale",
					"details": {
						"expected": 10,
						"current": {
							"id": 12, "name": "bench-1", "version": 11,
							"created_at": "2026-12-01T00:00:00Z", "updated_at": "2026-12-01T00:01:00Z",
							"derived": {"waiting": 1}, "concurrency": 1, "paused": false,
							"entries": [{"id": 99}], "active": [43, 44]
						}
					}
				}`))
				return
			}
			if r.Header.Get("If-Match") != `"11"` || body.Version != 11 {
				t.Errorf("attempt 2 wrong version/etag: %q / %d", r.Header.Get("If-Match"), body.Version)
			}
			if body.Concurrency != 4 || !body.Paused || len(body.Active) != 2 || string(body.Entries) != `[{"id":99}]` {
				t.Errorf("attempt 2 lost runtime fields or config: %+v entries=%s", body, string(body.Entries))
			}
			_, _ = w.Write([]byte(`{
				"id": 12, "name": "bench-1", "version": 12,
				"created_at": "2026-12-01T00:00:00Z", "updated_at": "2026-12-01T00:02:00Z",
				"derived": {"waiting": 1}, "concurrency": 4, "paused": true,
				"entries": [{"id": 99}], "active": [43, 44]
			}`))
		}
	}))
	defer srv.Close()

	c, err := New(Config{Endpoint: srv.URL, Token: "test-tok"})
	if err != nil {
		t.Fatal(err)
	}
	q, err := c.UpdateQueue(context.Background(), 12, 4, true)
	if err != nil {
		t.Fatal(err)
	}
	if q.Version != 12 || q.Concurrency != 4 || !q.Paused || puts.Load() != 2 {
		t.Fatalf("unexpected result: %+v puts=%d", q, puts.Load())
	}
}
