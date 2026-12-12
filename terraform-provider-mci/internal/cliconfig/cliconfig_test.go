package cliconfig

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
)

const sample = `
[server]
listen = "0.0.0.0:8420"

[cli]
context = "prod"
output = "json"

[cli.contexts.prod]
api_url = "https://ci.example.com/"
token = " prod-tok\n"
project = "infra"
ca_fingerprint = "sha256:ab"
some_future_key = 1

[cli.contexts.local]
api_url = "http://127.0.0.1:8420"
token_path = "TOKEN_PATH"
`

func write(t *testing.T, dir, text string) string {
	t.Helper()
	p := filepath.Join(dir, "config.toml")
	if err := os.WriteFile(p, []byte(text), 0o600); err != nil {
		t.Fatal(err)
	}
	return p
}

func TestSelectFollowsTheCLI(t *testing.T) {
	dir := t.TempDir()
	tokenFile := filepath.Join(dir, "local.token")
	if err := os.WriteFile(tokenFile, []byte("local-tok\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	cfg, err := Load(write(t, dir, strings.Replace(sample, "TOKEN_PATH", tokenFile, 1)))
	if err != nil {
		t.Fatal(err)
	}

	// No name and no endpoint: the current context.
	c, ok, err := cfg.Select("", "")
	if err != nil || !ok || c.Project != "infra" {
		t.Fatalf("current: %+v %v %v", c, ok, err)
	}
	if tok, _ := c.BearerToken(); tok != "prod-tok" {
		t.Fatalf("token %q", tok)
	}

	// An endpoint picks the context for that server, ignoring a trailing slash.
	c, ok, err = cfg.Select("", "http://127.0.0.1:8420/")
	if err != nil || !ok {
		t.Fatalf("by endpoint: %v %v", ok, err)
	}
	if tok, err := c.BearerToken(); tok != "local-tok" || err != nil {
		t.Fatalf("token_path: %q %v", tok, err)
	}
	if _, ok, err := cfg.Select("", "https://other.example.com"); ok || err != nil {
		t.Fatalf("an unknown endpoint selects nothing: %v %v", ok, err)
	}

	// A name wins, must exist, and must agree with an endpoint given too.
	if c, ok, err := cfg.Select("local", ""); !ok || err != nil || c.APIURL != "http://127.0.0.1:8420" {
		t.Fatalf("by name: %+v %v %v", c, ok, err)
	}
	if _, _, err := cfg.Select("nope", ""); err == nil || !strings.Contains(err.Error(), `no context named "nope"`) {
		t.Fatalf("missing name: %v", err)
	}
	if _, _, err := cfg.Select("prod", "http://127.0.0.1:8420"); err == nil || !strings.Contains(err.Error(), "is for") {
		t.Fatalf("mismatch: %v", err)
	}
}

func TestLoadLocatesTheFileAsTheCLIDoes(t *testing.T) {
	dir := t.TempDir()
	t.Setenv("XDG_CONFIG_HOME", dir)

	// No default file: nothing to read, and nothing selected.
	cfg, err := Load("")
	if err != nil || cfg.Path != "" {
		t.Fatalf("no file: %+v %v", cfg, err)
	}
	if _, ok, err := cfg.Select("", ""); ok || err != nil {
		t.Fatalf("empty select: %v %v", ok, err)
	}
	if _, _, err := cfg.Select("prod", ""); err == nil {
		t.Fatal("a named context needs a file")
	}

	// An explicit file must exist.
	if _, err := Load(filepath.Join(dir, "missing.toml")); err == nil {
		t.Fatal("an explicit missing file is an error")
	}

	// The default file under XDG_CONFIG_HOME.
	if err := os.MkdirAll(filepath.Join(dir, "metor-ci"), 0o700); err != nil {
		t.Fatal(err)
	}
	write(t, filepath.Join(dir, "metor-ci"), "[cli]\ncontext = \"a\"\n[cli.contexts.a]\napi_url = \"https://a\"\n")
	cfg, err = Load("")
	if err != nil || cfg.Path != filepath.Join(dir, "metor-ci", "config.toml") || cfg.Contexts["a"].APIURL != "https://a" {
		t.Fatalf("default file: %+v %v", cfg, err)
	}

	// A current context the file doesn't define is an error, as in the CLI.
	cfg.Current = "gone"
	if _, _, err := cfg.Select("", ""); err == nil {
		t.Fatal("a dangling current context is an error")
	}
}
