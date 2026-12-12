// Package cliconfig reads the metor-ci CLI's config file, so the provider can use the server,
// token, project and CAs that `metor-ci auth login` saved, as the CLI itself would.
//
// The CLI keeps them in `[cli.contexts.NAME]` tables of `$METOR_CI_CONFIG`, or by default
// `$XDG_CONFIG_HOME/metor-ci/config.toml` (`~/.config/metor-ci/config.toml`), with
// `[cli] context` naming the current one. Only those keys are read, and unknown keys are
// ignored, so a newer CLI's file still loads.
package cliconfig

import (
	"errors"
	"fmt"
	"io/fs"
	"os"
	"path/filepath"
	"strings"

	"github.com/BurntSushi/toml"
)

// Context is one server the CLI talks to: `[cli.contexts.NAME]`.
type Context struct {
	APIURL    string `toml:"api_url"`
	Token     string `toml:"token"`
	TokenPath string `toml:"token_path"`
	Project   string `toml:"project"`
	CACert    string `toml:"ca_cert"`
	CACertPEM string `toml:"ca_cert_pem"`
}

// Config is the `[cli]` block, as far as the provider reads it.
type Config struct {
	// Path is the file it was read from, or "" when there was none.
	Path     string
	Current  string             `toml:"context"`
	Contexts map[string]Context `toml:"contexts"`
}

type file struct {
	CLI Config `toml:"cli"`
}

// DefaultPath is `$XDG_CONFIG_HOME/metor-ci/config.toml`, falling back to
// `~/.config/metor-ci/config.toml`, as the CLI resolves it on every platform.
func DefaultPath() string {
	base := os.Getenv("XDG_CONFIG_HOME")
	if base == "" {
		base = filepath.Join(home(), ".config")
	}
	return filepath.Join(base, "metor-ci", "config.toml")
}

// Load reads the config at `explicit`, which must exist, or else at DefaultPath when it
// exists. With neither it returns an empty Config.
func Load(explicit string) (Config, error) {
	path := ExpandTilde(explicit)
	if path == "" {
		path = DefaultPath()
	}
	data, err := os.ReadFile(path)
	if explicit == "" && errors.Is(err, fs.ErrNotExist) {
		return Config{}, nil
	}
	if err != nil {
		return Config{}, fmt.Errorf("read metor-ci config: %w", err)
	}
	var f file
	if _, err := toml.Decode(string(data), &f); err != nil {
		return Config{}, fmt.Errorf("parse metor-ci config %s: %w", path, err)
	}
	f.CLI.Path = path
	return f.CLI, nil
}

// Select picks a context as the CLI does: `name` when given, which must exist and, when
// `endpoint` is also given, be for that server; else the context for `endpoint`; else the
// current one. It returns ok false when none applies.
func (c Config) Select(name, endpoint string) (ctx Context, ok bool, err error) {
	switch {
	case name != "":
		ctx, ok = c.Contexts[name]
		if !ok {
			return Context{}, false, fmt.Errorf("no context named %q in %s", name, c.describe())
		}
		if endpoint != "" && !SameServer(endpoint, ctx.APIURL) {
			return Context{}, false, fmt.Errorf("context %q is for %s, not %s", name, ctx.APIURL, endpoint)
		}
		return ctx, true, nil
	case endpoint != "":
		for _, ctx := range c.Contexts {
			if SameServer(endpoint, ctx.APIURL) {
				return ctx, true, nil
			}
		}
		return Context{}, false, nil
	case c.Current != "":
		ctx, ok = c.Contexts[c.Current]
		if !ok {
			return Context{}, false, fmt.Errorf("the current context %q is not in %s", c.Current, c.describe())
		}
		return ctx, true, nil
	}
	return Context{}, false, nil
}

func (c Config) describe() string {
	if c.Path == "" {
		return "the metor-ci config (there is no config file)"
	}
	return c.Path
}

// BearerToken is the context's `token`, else the contents of its `token_path`, trimmed.
func (c Context) BearerToken() (string, error) {
	if t := strings.TrimSpace(c.Token); t != "" {
		return t, nil
	}
	if c.TokenPath == "" {
		return "", nil
	}
	data, err := os.ReadFile(ExpandTilde(c.TokenPath))
	if err != nil {
		return "", fmt.Errorf("read token file: %w", err)
	}
	return strings.TrimSpace(string(data)), nil
}

// SameServer reports whether two server URLs name the same server, ignoring a trailing slash.
func SameServer(a, b string) bool {
	return strings.TrimRight(a, "/") == strings.TrimRight(b, "/")
}

// ExpandTilde expands a leading `~/`.
func ExpandTilde(p string) string {
	if p == "~" {
		return home()
	}
	if rest, ok := strings.CutPrefix(p, "~/"); ok {
		return filepath.Join(home(), rest)
	}
	return p
}

func home() string {
	if h, err := os.UserHomeDir(); err == nil {
		return h
	}
	return "."
}
