package client

import (
	"bytes"
	"context"
	"crypto/tls"
	"crypto/x509"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"os"
	"strconv"
	"strings"
	"time"
)

const (
	apiPrefix     = "/api/v1"
	maxRetries    = 10
	retryBaseWait = 15 * time.Millisecond
	retryMaxWait  = 500 * time.Millisecond
)

// Config configures a metor-ci API client.
type Config struct {
	Endpoint   string
	Token      string
	CACertPath string
	CACertPEM  string
	HTTPClient *http.Client
}

// Client talks to a metor-ci server over HTTP/JSON.
type Client struct {
	baseURL string
	token   string
	http    *http.Client
}

// New creates a Client from cfg.
func New(cfg Config) (*Client, error) {
	endpoint := strings.TrimRight(strings.TrimSpace(cfg.Endpoint), "/")
	if endpoint == "" {
		return nil, errors.New("endpoint is required")
	}
	u, err := url.Parse(endpoint)
	if err != nil || u.Scheme == "" || u.Host == "" {
		return nil, fmt.Errorf("invalid endpoint %q", cfg.Endpoint)
	}

	httpClient := cfg.HTTPClient
	if httpClient == nil {
		transport := http.DefaultTransport.(*http.Transport).Clone()
		var pemBytes []byte
		switch {
		case cfg.CACertPEM != "":
			pemBytes = []byte(cfg.CACertPEM)
		case cfg.CACertPath != "":
			pemBytes, err = os.ReadFile(cfg.CACertPath)
			if err != nil {
				return nil, fmt.Errorf("read ca_cert %q: %w", cfg.CACertPath, err)
			}
		}
		if len(pemBytes) > 0 {
			pool, err := x509.SystemCertPool()
			if err != nil || pool == nil {
				pool = x509.NewCertPool()
			}
			if !pool.AppendCertsFromPEM(pemBytes) {
				return nil, errors.New("failed to parse CA certificate PEM")
			}
			transport.TLSClientConfig = &tls.Config{
				RootCAs:    pool,
				MinVersion: tls.VersionTLS12,
			}
		}
		httpClient = &http.Client{
			Timeout:   30 * time.Second,
			Transport: transport,
		}
	}

	return &Client{
		baseURL: endpoint,
		token:   cfg.Token,
		http:    httpClient,
	}, nil
}

// BaseURL returns the normalized server root URL without trailing slash.
func (c *Client) BaseURL() string {
	return c.baseURL
}

func projectPrefix(project string) string {
	return "/projects/" + url.PathEscape(project)
}

func formatETag(version int64) string {
	return fmt.Sprintf(`"%d"`, version)
}

func IsNotFound(err error) bool {
	var apiErr *APIError
	return errors.As(err, &apiErr) && apiErr.IsNotFound()
}

func (c *Client) do(
	ctx context.Context,
	method string,
	path string,
	authed bool,
	ifMatch *int64,
	body any,
	out any,
) error {
	var bodyReader io.Reader
	if body != nil {
		data, err := json.Marshal(body)
		if err != nil {
			return fmt.Errorf("marshal request: %w", err)
		}
		bodyReader = bytes.NewReader(data)
	}

	req, err := http.NewRequestWithContext(ctx, method, c.baseURL+path, bodyReader)
	if err != nil {
		return fmt.Errorf("build request: %w", err)
	}
	req.Header.Set("Accept", "application/json")
	if body != nil {
		req.Header.Set("Content-Type", "application/json")
	}
	if authed && c.token != "" {
		req.Header.Set("Authorization", "Bearer "+c.token)
	}
	if ifMatch != nil {
		req.Header.Set("If-Match", formatETag(*ifMatch))
	}

	resp, err := c.http.Do(req)
	if err != nil {
		return err
	}
	defer resp.Body.Close()

	respBytes, err := io.ReadAll(resp.Body)
	if err != nil {
		return fmt.Errorf("read response: %w", err)
	}

	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		apiErr := &APIError{HTTPStatus: resp.StatusCode}
		if err := json.Unmarshal(respBytes, apiErr); err != nil || apiErr.Code == "" {
			apiErr.Code = fmt.Sprintf("HTTP-%d", resp.StatusCode)
			apiErr.Name = http.StatusText(resp.StatusCode)
			apiErr.Message = strings.TrimSpace(string(respBytes))
		}
		return apiErr
	}

	if out == nil || len(respBytes) == 0 {
		return nil
	}
	if rawOut, ok := out.(*[]byte); ok {
		*rawOut = respBytes
		return nil
	}
	if err := json.Unmarshal(respBytes, out); err != nil {
		return fmt.Errorf("decode response from %s %s: %w", method, path, err)
	}
	return nil
}

// retryPut runs a GET -> build PUT body -> PUT loop, retrying on 409 version_conflict
// using details.current on the first conflict and re-fetching with backoff thereafter.
func retryPut[T any, P any](
	ctx context.Context,
	c *Client,
	path string,
	build func(current *T) (P, int64),
) (*T, error) {
	var current T
	if err := c.do(ctx, http.MethodGet, path, true, nil, nil, &current); err != nil {
		return nil, err
	}

	wait := retryBaseWait
	for attempt := 1; attempt <= maxRetries; attempt++ {
		putBody, ver := build(&current)
		var updated T
		err := c.do(ctx, http.MethodPut, path, true, &ver, putBody, &updated)
		if err == nil {
			return &updated, nil
		}

		var apiErr *APIError
		if !errors.As(err, &apiErr) || !apiErr.IsConflict() || attempt == maxRetries {
			return nil, err
		}

		if attempt == 1 {
			if raw := apiErr.ConflictCurrent(); len(raw) > 0 {
				var fromErr T
				if uErr := json.Unmarshal(raw, &fromErr); uErr == nil {
					current = fromErr
					continue
				}
			}
		}

		select {
		case <-ctx.Done():
			return nil, ctx.Err()
		case <-time.After(wait):
		}
		wait *= 2
		if wait > retryMaxWait {
			wait = retryMaxWait
		}
		var refreshed T
		if gErr := c.do(ctx, http.MethodGet, path, true, nil, nil, &refreshed); gErr != nil {
			return nil, gErr
		}
		current = refreshed
	}
	return nil, errors.New("unreachable")
}

// ---------- Info & OIDC ----------

func (c *Client) GetServerInfo(ctx context.Context) (*ServerInfo, error) {
	var out ServerInfo
	if err := c.do(ctx, http.MethodGet, apiPrefix+"/info", true, nil, nil, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

func (c *Client) GetOpenIDConfiguration(ctx context.Context) (*OpenIDConfiguration, error) {
	var out OpenIDConfiguration
	if err := c.do(ctx, http.MethodGet, "/.well-known/openid-configuration", false, nil, nil, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

func (c *Client) GetJWKS(ctx context.Context) ([]byte, error) {
	var raw []byte
	if err := c.do(ctx, http.MethodGet, "/.well-known/jwks", false, nil, nil, &raw); err != nil {
		return nil, err
	}
	return raw, nil
}

// ---------- Projects ----------

func (c *Client) CreateProject(ctx context.Context, req CreateProject) (*Project, error) {
	var out Project
	if err := c.do(ctx, http.MethodPost, apiPrefix+"/projects", true, nil, req, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

func (c *Client) GetProject(ctx context.Context, ref string) (*Project, error) {
	var out Project
	if err := c.do(ctx, http.MethodGet, apiPrefix+"/projects/"+url.PathEscape(ref), true, nil, nil, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

func (c *Client) UpdateProject(ctx context.Context, id int64, description *string, metadata json.RawMessage, idTokenSub []string) (*Project, error) {
	path := apiPrefix + "/projects/" + strconv.FormatInt(id, 10)
	return retryPut(ctx, c, path, func(cur *Project) (PutProject, int64) {
		return PutProject{
			ID:          cur.ID,
			Name:        cur.Name,
			Version:     cur.Version,
			Description: description,
			Metadata:    metadata,
			IDTokenSub:  idTokenSub,
		}, cur.Version
	})
}

func (c *Client) DeleteProject(ctx context.Context, id int64) error {
	return c.do(ctx, http.MethodDelete, apiPrefix+"/projects/"+strconv.FormatInt(id, 10), true, nil, nil, nil)
}

// ---------- Queues ----------

func (c *Client) CreateQueue(ctx context.Context, project string, req CreateQueue) (*Queue, error) {
	var out Queue
	path := apiPrefix + projectPrefix(project) + "/queues"
	if err := c.do(ctx, http.MethodPost, path, true, nil, req, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

func (c *Client) GetQueue(ctx context.Context, id int64) (*Queue, error) {
	var out Queue
	path := apiPrefix + "/queues/" + strconv.FormatInt(id, 10)
	if err := c.do(ctx, http.MethodGet, path, true, nil, nil, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

func (c *Client) GetQueueByName(ctx context.Context, project, name string) (*Queue, error) {
	var out Queue
	path := apiPrefix + projectPrefix(project) + "/queues/" + url.PathEscape(name)
	if err := c.do(ctx, http.MethodGet, path, true, nil, nil, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

func (c *Client) UpdateQueue(ctx context.Context, id int64, concurrency uint32, paused bool) (*Queue, error) {
	path := apiPrefix + "/queues/" + strconv.FormatInt(id, 10)
	return retryPut(ctx, c, path, func(cur *Queue) (PutQueue, int64) {
		entries := cur.Entries
		if len(entries) == 0 {
			entries = json.RawMessage("[]")
		}
		active := cur.Active
		if active == nil {
			active = []int64{}
		}
		return PutQueue{
			ID:          cur.ID,
			Name:        cur.Name,
			Version:     cur.Version,
			Concurrency: concurrency,
			Paused:      paused,
			Entries:     entries,
			Active:      active,
		}, cur.Version
	})
}

func (c *Client) DeleteQueue(ctx context.Context, id int64) error {
	return c.do(ctx, http.MethodDelete, apiPrefix+"/queues/"+strconv.FormatInt(id, 10), true, nil, nil, nil)
}

// ---------- JobSpecs ----------

func (c *Client) CreateJobSpec(ctx context.Context, project string, req CreateJobSpec) (*JobSpec, error) {
	var out JobSpec
	path := apiPrefix + projectPrefix(project) + "/job_specs"
	if err := c.do(ctx, http.MethodPost, path, true, nil, req, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

func (c *Client) GetJobSpec(ctx context.Context, id int64) (*JobSpec, error) {
	var out JobSpec
	path := apiPrefix + "/job_specs/" + strconv.FormatInt(id, 10)
	if err := c.do(ctx, http.MethodGet, path, true, nil, nil, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

func (c *Client) GetJobSpecByName(ctx context.Context, project, name string) (*JobSpec, error) {
	var out JobSpec
	path := apiPrefix + projectPrefix(project) + "/job_specs/" + url.PathEscape(name)
	if err := c.do(ctx, http.MethodGet, path, true, nil, nil, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

func (c *Client) UpdateJobSpec(ctx context.Context, id int64, description *string, program string) (*JobSpec, error) {
	path := apiPrefix + "/job_specs/" + strconv.FormatInt(id, 10)
	return retryPut(ctx, c, path, func(cur *JobSpec) (PutJobSpec, int64) {
		return PutJobSpec{
			ID:          cur.ID,
			Name:        cur.Name,
			Version:     cur.Version,
			Description: description,
			Program:     program,
		}, cur.Version
	})
}

func (c *Client) DeleteJobSpec(ctx context.Context, id int64) error {
	return c.do(ctx, http.MethodDelete, apiPrefix+"/job_specs/"+strconv.FormatInt(id, 10), true, nil, nil, nil)
}

func (c *Client) CheckJobSpec(ctx context.Context, project string, req CheckSpec) (*SpecChecked, error) {
	var out SpecChecked
	path := apiPrefix + projectPrefix(project) + "/job_specs/check"
	if err := c.do(ctx, http.MethodPost, path, true, nil, req, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

// ---------- Webhooks ----------

func (c *Client) CreateWebhook(ctx context.Context, project string, req CreateWebhook) (*Webhook, error) {
	var out Webhook
	path := apiPrefix + projectPrefix(project) + "/webhooks"
	if err := c.do(ctx, http.MethodPost, path, true, nil, req, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

func (c *Client) GetWebhook(ctx context.Context, id int64) (*Webhook, error) {
	var out Webhook
	path := apiPrefix + "/webhooks/" + strconv.FormatInt(id, 10)
	if err := c.do(ctx, http.MethodGet, path, true, nil, nil, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

func (c *Client) GetWebhookByName(ctx context.Context, project, name string) (*Webhook, error) {
	var out Webhook
	path := apiPrefix + projectPrefix(project) + "/webhooks/" + url.PathEscape(name)
	if err := c.do(ctx, http.MethodGet, path, true, nil, nil, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

func (c *Client) UpdateWebhook(ctx context.Context, id int64, specID int64, args, when *string, verify WebhookVerify, bodyFormat string) (*Webhook, error) {
	path := apiPrefix + "/webhooks/" + strconv.FormatInt(id, 10)
	return retryPut(ctx, c, path, func(cur *Webhook) (PutWebhook, int64) {
		return PutWebhook{
			ID:          cur.ID,
			Name:        cur.Name,
			Version:     cur.Version,
			Spec:        specID,
			Args:        args,
			When:        when,
			Verify:      verify,
			BodyFormat:  bodyFormat,
			SecretSetAt: cur.SecretSetAt,
		}, cur.Version
	})
}

func (c *Client) DeleteWebhook(ctx context.Context, id int64) error {
	return c.do(ctx, http.MethodDelete, apiPrefix+"/webhooks/"+strconv.FormatInt(id, 10), true, nil, nil, nil)
}

func (c *Client) SetWebhookSecret(ctx context.Context, id int64, secret string) (*Webhook, error) {
	var out Webhook
	path := apiPrefix + "/webhooks/" + strconv.FormatInt(id, 10) + "/secret"
	if err := c.do(ctx, http.MethodPut, path, true, nil, SetSecret{Secret: secret}, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

func (c *Client) DeleteWebhookSecret(ctx context.Context, id int64) (*Webhook, error) {
	var out Webhook
	path := apiPrefix + "/webhooks/" + strconv.FormatInt(id, 10) + "/secret"
	if err := c.do(ctx, http.MethodDelete, path, true, nil, nil, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

// ---------- IdentityProviders ----------

func (c *Client) CreateIdentityProvider(ctx context.Context, req CreateIdentityProvider) (*IdentityProvider, error) {
	var out IdentityProvider
	if err := c.do(ctx, http.MethodPost, apiPrefix+"/identity_providers", true, nil, req, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

func (c *Client) GetIdentityProvider(ctx context.Context, ref string) (*IdentityProvider, error) {
	var out IdentityProvider
	path := apiPrefix + "/identity_providers/" + url.PathEscape(ref)
	if err := c.do(ctx, http.MethodGet, path, true, nil, nil, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

func (c *Client) UpdateIdentityProvider(ctx context.Context, id int64, req PutIdentityProvider) (*IdentityProvider, error) {
	path := apiPrefix + "/identity_providers/" + strconv.FormatInt(id, 10)
	return retryPut(ctx, c, path, func(cur *IdentityProvider) (PutIdentityProvider, int64) {
		p := req
		p.ID = cur.ID
		p.Name = cur.Name
		p.Version = cur.Version
		p.SecretSetAt = cur.SecretSetAt
		if p.ExtraScopes == nil {
			p.ExtraScopes = []string{}
		}
		return p, cur.Version
	})
}

func (c *Client) DeleteIdentityProvider(ctx context.Context, id int64) error {
	return c.do(ctx, http.MethodDelete, apiPrefix+"/identity_providers/"+strconv.FormatInt(id, 10), true, nil, nil, nil)
}

func (c *Client) SetIdentityProviderSecret(ctx context.Context, id int64, secret string) (*IdentityProvider, error) {
	var out IdentityProvider
	path := apiPrefix + "/identity_providers/" + strconv.FormatInt(id, 10) + "/secret"
	if err := c.do(ctx, http.MethodPut, path, true, nil, SetSecret{Secret: secret}, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

func (c *Client) DeleteIdentityProviderSecret(ctx context.Context, id int64) (*IdentityProvider, error) {
	var out IdentityProvider
	path := apiPrefix + "/identity_providers/" + strconv.FormatInt(id, 10) + "/secret"
	if err := c.do(ctx, http.MethodDelete, path, true, nil, nil, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

// ---------- RoleBindings ----------

func (c *Client) CreateRoleBinding(ctx context.Context, req CreateRoleBinding) (*RoleBinding, error) {
	var out RoleBinding
	if err := c.do(ctx, http.MethodPost, apiPrefix+"/role_bindings", true, nil, req, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

func (c *Client) GetRoleBinding(ctx context.Context, ref string) (*RoleBinding, error) {
	var out RoleBinding
	path := apiPrefix + "/role_bindings/" + url.PathEscape(ref)
	if err := c.do(ctx, http.MethodGet, path, true, nil, nil, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

func (c *Client) UpdateRoleBinding(ctx context.Context, id int64, req PutRoleBinding) (*RoleBinding, error) {
	path := apiPrefix + "/role_bindings/" + strconv.FormatInt(id, 10)
	return retryPut(ctx, c, path, func(cur *RoleBinding) (PutRoleBinding, int64) {
		p := req
		p.ID = cur.ID
		p.Name = cur.Name
		p.Version = cur.Version
		p.Provider = cur.Provider
		if p.Grant.Rights == nil {
			p.Grant.Rights = []Right{}
		}
		return p, cur.Version
	})
}

func (c *Client) DeleteRoleBinding(ctx context.Context, id int64) error {
	return c.do(ctx, http.MethodDelete, apiPrefix+"/role_bindings/"+strconv.FormatInt(id, 10), true, nil, nil, nil)
}
