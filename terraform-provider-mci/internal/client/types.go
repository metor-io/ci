package client

import (
	"encoding/json"
	"fmt"
	"strings"
)

// APIError is the error payload returned by metor-ci on every non-2xx API response.
type APIError struct {
	HTTPStatus int             `json:"-"`
	Code       string          `json:"code"`
	Name       string          `json:"name"`
	Message    string          `json:"message"`
	Details    json.RawMessage `json:"details,omitempty"`
}

// Violation is one item of APIError.Details.violations on 422 validation errors.
type Violation struct {
	Path    string `json:"path"`
	Code    string `json:"code"`
	Name    string `json:"name"`
	Message string `json:"message"`
}

func (e *APIError) Error() string {
	var b strings.Builder
	fmt.Fprintf(&b, "%s (%s, HTTP %d): %s", e.Code, e.Name, e.HTTPStatus, e.Message)
	if vs := e.Violations(); len(vs) > 0 {
		for _, v := range vs {
			fmt.Fprintf(&b, "\n  - %s [%s]: %s", v.Path, v.Code, v.Message)
		}
	}
	return b.String()
}

// IsNotFound reports whether the error is an HTTP 404 / not_found response.
func (e *APIError) IsNotFound() bool {
	return e.HTTPStatus == 404 || e.Name == "not_found" || e.Code == "MCI-3004"
}

// IsConflict reports whether the error is a version_conflict (409 / MCI-3005).
func (e *APIError) IsConflict() bool {
	return e.Name == "version_conflict" || e.Code == "MCI-3005"
}

// Violations extracts structured validation violations from Details, if present.
func (e *APIError) Violations() []Violation {
	if len(e.Details) == 0 {
		return nil
	}
	var d struct {
		Violations []Violation `json:"violations"`
	}
	if err := json.Unmarshal(e.Details, &d); err != nil {
		return nil
	}
	return d.Violations
}

// ConflictCurrent extracts details.current from a version_conflict error, if present.
func (e *APIError) ConflictCurrent() json.RawMessage {
	if len(e.Details) == 0 {
		return nil
	}
	var d struct {
		Current json.RawMessage `json:"current"`
	}
	if err := json.Unmarshal(e.Details, &d); err != nil || len(d.Current) == 0 || string(d.Current) == "null" {
		return nil
	}
	return d.Current
}

// ObjectEnvelope holds the row columns shared by every stored metor-ci object.
type ObjectEnvelope struct {
	ID        int64  `json:"id"`
	Name      string `json:"name"`
	Project   *int64 `json:"project,omitempty"`
	Version   int64  `json:"version"`
	CreatedAt string `json:"created_at"`
	UpdatedAt string `json:"updated_at"`
}

// ---------- Project ----------

type Project struct {
	ObjectEnvelope
	Description *string         `json:"description,omitempty"`
	Metadata    json.RawMessage `json:"metadata,omitempty"`
	IDTokenSub  []string        `json:"id_token_sub,omitempty"`
}

type CreateProject struct {
	Name        string          `json:"name"`
	Description *string         `json:"description,omitempty"`
	Metadata    json.RawMessage `json:"metadata,omitempty"`
	IDTokenSub  []string        `json:"id_token_sub,omitempty"`
}

type PutProject struct {
	ID          int64           `json:"id"`
	Name        string          `json:"name"`
	Version     int64           `json:"version"`
	Description *string         `json:"description,omitempty"`
	Metadata    json.RawMessage `json:"metadata,omitempty"`
	IDTokenSub  []string        `json:"id_token_sub,omitempty"`
}

// ---------- Queue ----------

type QueueDerived struct {
	Waiting uint32 `json:"waiting"`
}

type Queue struct {
	ObjectEnvelope
	Derived     QueueDerived    `json:"derived"`
	Concurrency uint32          `json:"concurrency"`
	Paused      bool            `json:"paused"`
	Entries     json.RawMessage `json:"entries"`
	Active      []int64         `json:"active"`
}

type CreateQueue struct {
	Name        string `json:"name"`
	Concurrency uint32 `json:"concurrency"`
	Paused      bool   `json:"paused"`
}

type PutQueue struct {
	ID          int64           `json:"id"`
	Name        string          `json:"name"`
	Version     int64           `json:"version"`
	Concurrency uint32          `json:"concurrency"`
	Paused      bool            `json:"paused"`
	Entries     json.RawMessage `json:"entries"`
	Active      []int64         `json:"active"`
}

// ---------- JobSpec ----------

type SpecInput struct {
	Name        string          `json:"name"`
	Kind        string          `json:"kind"`
	Default     json.RawMessage `json:"default,omitempty"`
	Description *string         `json:"description,omitempty"`
	Multiline   bool            `json:"multiline,omitempty"`
	Pattern     *string         `json:"pattern,omitempty"`
	Min         *float64        `json:"min,omitempty"`
	Max         *float64        `json:"max,omitempty"`
	Options     []string        `json:"options,omitempty"`
}

type LastRun struct {
	Number    uint64 `json:"number"`
	State     string `json:"state"`
	CreatedAt string `json:"created_at"`
}

type JobSpec struct {
	ObjectEnvelope
	Description *string         `json:"description,omitempty"`
	Program     string          `json:"program"`
	Inputs      []SpecInput     `json:"inputs"`
	Revision    uint32          `json:"revision"`
	Metadata    json.RawMessage `json:"metadata,omitempty"`
	LastRun     *LastRun        `json:"last_run,omitempty"`
}

type CreateJobSpec struct {
	Name        string  `json:"name"`
	Description *string `json:"description,omitempty"`
	Program     string  `json:"program"`
}

type PutJobSpec struct {
	ID          int64   `json:"id"`
	Name        string  `json:"name"`
	Version     int64   `json:"version"`
	Description *string `json:"description,omitempty"`
	Program     string  `json:"program"`
}

type CheckSpec struct {
	Program string         `json:"program"`
	Args    map[string]any `json:"args,omitempty"`
}

type SpecChecked struct {
	Inputs  []SpecInput `json:"inputs"`
	Printed []string    `json:"printed,omitempty"`
}

// ---------- Webhook ----------

type WebhookVerify struct {
	Kind   string  `json:"kind"`
	Header *string `json:"header,omitempty"`
	Prefix *string `json:"prefix,omitempty"`
}

type WebhookDerived struct {
	SecretSet bool `json:"secret_set"`
}

type Webhook struct {
	ObjectEnvelope
	Derived     WebhookDerived `json:"derived"`
	Spec        int64          `json:"spec"`
	Args        *string        `json:"args,omitempty"`
	When        *string        `json:"when,omitempty"`
	Verify      WebhookVerify  `json:"verify"`
	BodyFormat  string         `json:"body_format"`
	SecretSetAt *string        `json:"secret_set_at,omitempty"`
}

type CreateWebhook struct {
	Name       string        `json:"name"`
	Spec       int64         `json:"spec"`
	Args       *string       `json:"args,omitempty"`
	When       *string       `json:"when,omitempty"`
	Verify     WebhookVerify `json:"verify"`
	BodyFormat string        `json:"body_format"`
}

type PutWebhook struct {
	ID          int64         `json:"id"`
	Name        string        `json:"name"`
	Version     int64         `json:"version"`
	Spec        int64         `json:"spec"`
	Args        *string       `json:"args,omitempty"`
	When        *string       `json:"when,omitempty"`
	Verify      WebhookVerify `json:"verify"`
	BodyFormat  string        `json:"body_format"`
	SecretSetAt *string       `json:"secret_set_at,omitempty"`
}

type SetSecret struct {
	Secret string `json:"secret"`
}

// ---------- Access: Grant, IdentityProvider, RoleBinding ----------

type Right struct {
	Op       string  `json:"op"`
	Resource string  `json:"resource"`
	Name     *string `json:"name,omitempty"`
}

type Grant struct {
	Role   *string `json:"role,omitempty"`
	Rights []Right `json:"rights"`
}

type IdentityProviderDerived struct {
	SecretSet bool `json:"secret_set"`
}

type IdentityProvider struct {
	ObjectEnvelope
	Derived IdentityProviderDerived `json:"derived"`

	// Flattened ProviderKind fields.
	Kind        string  `json:"kind"`
	Issuer      *string `json:"issuer,omitempty"`
	GroupsClaim *string `json:"groups_claim,omitempty"`
	Tenant      *string `json:"tenant,omitempty"`
	Authority   *string `json:"authority,omitempty"`
	GraphURL    *string `json:"graph_url,omitempty"`
	APIURL      *string `json:"api_url,omitempty"`

	DisplayName  string   `json:"display_name"`
	ClientID     string   `json:"client_id"`
	Enabled      bool     `json:"enabled"`
	DefaultGrant *Grant   `json:"default_grant,omitempty"`
	ExtraScopes  []string `json:"extra_scopes"`
	SecretSetAt  *string  `json:"secret_set_at,omitempty"`
}

type CreateIdentityProvider struct {
	Name        string  `json:"name"`
	Kind        string  `json:"kind"`
	Issuer      *string `json:"issuer,omitempty"`
	GroupsClaim *string `json:"groups_claim,omitempty"`
	Tenant      *string `json:"tenant,omitempty"`
	Authority   *string `json:"authority,omitempty"`
	GraphURL    *string `json:"graph_url,omitempty"`
	APIURL      *string `json:"api_url,omitempty"`

	DisplayName  string   `json:"display_name"`
	ClientID     string   `json:"client_id"`
	Enabled      bool     `json:"enabled"`
	DefaultGrant *Grant   `json:"default_grant,omitempty"`
	ExtraScopes  []string `json:"extra_scopes,omitempty"`
}

type PutIdentityProvider struct {
	ID          int64   `json:"id"`
	Name        string  `json:"name"`
	Version     int64   `json:"version"`
	Kind        string  `json:"kind"`
	Issuer      *string `json:"issuer,omitempty"`
	GroupsClaim *string `json:"groups_claim,omitempty"`
	Tenant      *string `json:"tenant,omitempty"`
	Authority   *string `json:"authority,omitempty"`
	GraphURL    *string `json:"graph_url,omitempty"`
	APIURL      *string `json:"api_url,omitempty"`

	DisplayName  string   `json:"display_name"`
	ClientID     string   `json:"client_id"`
	Enabled      bool     `json:"enabled"`
	DefaultGrant *Grant   `json:"default_grant,omitempty"`
	ExtraScopes  []string `json:"extra_scopes"`
	SecretSetAt  *string  `json:"secret_set_at,omitempty"`
}

type Subject struct {
	Kind  string  `json:"kind"`
	ID    string  `json:"id,omitempty"`
	Login *string `json:"login,omitempty"`
	Email string  `json:"email,omitempty"`
}

type RoleBinding struct {
	ObjectEnvelope
	Provider    int64   `json:"provider"`
	Subject     Subject `json:"subject"`
	When        *string `json:"when,omitempty"`
	Grant       Grant   `json:"grant"`
	Description *string `json:"description,omitempty"`
}

type CreateRoleBinding struct {
	Name        string  `json:"name"`
	Provider    int64   `json:"provider"`
	Subject     Subject `json:"subject"`
	When        *string `json:"when,omitempty"`
	Grant       Grant   `json:"grant"`
	Description *string `json:"description,omitempty"`
}

type PutRoleBinding struct {
	ID          int64   `json:"id"`
	Name        string  `json:"name"`
	Version     int64   `json:"version"`
	Provider    int64   `json:"provider"`
	Subject     Subject `json:"subject"`
	When        *string `json:"when,omitempty"`
	Grant       Grant   `json:"grant"`
	Description *string `json:"description,omitempty"`
}

// ---------- Server Info & OIDC ----------

type ServerInfo struct {
	APIVersion           uint32  `json:"api_version"`
	ServerVersion        string  `json:"server_version"`
	RunnerStaleAfterSecs uint64  `json:"runner_stale_after_secs"`
	EventRetentionHours  uint64  `json:"event_retention_hours"`
	Now                  string  `json:"now"`
	TokenExpiresAt       *string `json:"token_expires_at,omitempty"`
	PublicURL            *string `json:"public_url,omitempty"`
}

type OpenIDConfiguration struct {
	Issuer                           string   `json:"issuer"`
	JWKSURI                          string   `json:"jwks_uri"`
	ResponseTypesSupported           []string `json:"response_types_supported"`
	SubjectTypesSupported            []string `json:"subject_types_supported"`
	IDTokenSigningAlgValuesSupported []string `json:"id_token_signing_alg_values_supported"`
	ScopesSupported                  []string `json:"scopes_supported"`
	ClaimsSupported                  []string `json:"claims_supported"`
}
