package provider

import (
	"context"
	"fmt"
	"os"

	"github.com/hashicorp/terraform-plugin-framework-validators/stringvalidator"
	"github.com/hashicorp/terraform-plugin-framework/datasource"
	"github.com/hashicorp/terraform-plugin-framework/path"
	"github.com/hashicorp/terraform-plugin-framework/provider"
	"github.com/hashicorp/terraform-plugin-framework/provider/schema"
	"github.com/hashicorp/terraform-plugin-framework/resource"
	"github.com/hashicorp/terraform-plugin-framework/schema/validator"
	"github.com/hashicorp/terraform-plugin-framework/types"
	"github.com/metor-io/terraform-provider-mci/internal/cliconfig"
	"github.com/metor-io/terraform-provider-mci/internal/client"
)

var _ provider.Provider = &mciProvider{}

// APIVersion is the metor-ci API version this provider speaks. Configure refuses a server that
// reports another, so a mismatch fails before any resource is read or written.
const APIVersion = 1

// ProviderData is passed to every resource and data source during Configure.
type ProviderData struct {
	Client         *client.Client
	DefaultProject string
}

type mciProvider struct {
	version string
}

type mciProviderModel struct {
	Endpoint       types.String `tfsdk:"endpoint"`
	Token          types.String `tfsdk:"token"`
	DefaultProject types.String `tfsdk:"default_project"`
	CACert         types.String `tfsdk:"ca_cert"`
	CACertPEM      types.String `tfsdk:"ca_cert_pem"`
	Context        types.String `tfsdk:"context"`
	ConfigPath     types.String `tfsdk:"config_path"`
}

func New(version string) func() provider.Provider {
	return func() provider.Provider {
		return &mciProvider{version: version}
	}
}

func (p *mciProvider) Metadata(_ context.Context, _ provider.MetadataRequest, resp *provider.MetadataResponse) {
	resp.TypeName = "mci"
	resp.Version = p.version
}

func (p *mciProvider) Schema(_ context.Context, _ provider.SchemaRequest, resp *provider.SchemaResponse) {
	resp.Schema = schema.Schema{
		Description: "Manage declarative metor-ci resources (projects, queues, job specs, webhooks, identity providers, and role bindings).",
		Attributes: map[string]schema.Attribute{
			"endpoint": schema.StringAttribute{
				Optional:    true,
				Description: "Base URL of the metor-ci server, such as `https://ci.metor.io`. Defaults to `METOR_CI_API_URL`, then the CLI context's `api_url`.",
			},
			"token": schema.StringAttribute{
				Optional:    true,
				Sensitive:   true,
				Description: "Bearer token, typically an admin token. Defaults to `METOR_CI_TOKEN`, then the CLI context's `token` or `token_path`, which is where `metor-ci auth login` saves it.",
			},
			"default_project": schema.StringAttribute{
				Optional:    true,
				Description: "Default project name for project-scoped resources. Defaults to `METOR_CI_PROJECT`, then the CLI context's `project`, then `default`.",
			},
			"ca_cert": schema.StringAttribute{
				Optional:    true,
				Description: "Path to a PEM file of additional trusted CAs. Defaults to `METOR_CI_CA_CERT`, then the CLI context's `ca_cert_pem` or `ca_cert`.",
				Validators: []validator.String{
					stringvalidator.ConflictsWith(path.MatchRoot("ca_cert_pem")),
				},
			},
			"ca_cert_pem": schema.StringAttribute{
				Optional:    true,
				Description: "Inline PEM of additional trusted CAs.",
				Validators: []validator.String{
					stringvalidator.ConflictsWith(path.MatchRoot("ca_cert")),
				},
			},
			"context": schema.StringAttribute{
				Optional:    true,
				Description: "The metor-ci CLI context to take unset settings from, as `metor-ci --context` does. Defaults to `METOR_CI_CONTEXT`, then the context whose `api_url` is `endpoint`, then the CLI's current context. The CLI config is read only when this is set or when `endpoint` or `token` is unset.",
			},
			"config_path": schema.StringAttribute{
				Optional:    true,
				Description: "The metor-ci CLI config file. Defaults to `METOR_CI_CONFIG`, then `$XDG_CONFIG_HOME/metor-ci/config.toml` or `~/.config/metor-ci/config.toml` when it exists.",
			},
		},
	}
}

func (p *mciProvider) Configure(ctx context.Context, req provider.ConfigureRequest, resp *provider.ConfigureResponse) {
	var cfg mciProviderModel
	resp.Diagnostics.Append(req.Config.Get(ctx, &cfg)...)
	if resp.Diagnostics.HasError() {
		return
	}

	if cfg.Endpoint.IsUnknown() {
		resp.Diagnostics.AddAttributeError(path.Root("endpoint"), "Unknown endpoint", "endpoint must be known during provider configuration.")
	}
	if cfg.Token.IsUnknown() {
		resp.Diagnostics.AddAttributeError(path.Root("token"), "Unknown token", "token must be known during provider configuration.")
	}
	if resp.Diagnostics.HasError() {
		return
	}

	if cfg.Context.IsUnknown() || cfg.ConfigPath.IsUnknown() {
		resp.Diagnostics.AddError("Unknown CLI context", "context and config_path must be known during provider configuration.")
		return
	}

	s := settings{
		endpoint:  envFallback(cfg.Endpoint, "METOR_CI_API_URL"),
		token:     envFallback(cfg.Token, "METOR_CI_TOKEN"),
		project:   envFallback(cfg.DefaultProject, "METOR_CI_PROJECT"),
		caCertPEM: cfg.CACertPEM.ValueString(),
	}
	if s.caCertPEM == "" {
		s.caCertPath = envFallback(cfg.CACert, "METOR_CI_CA_CERT")
	}
	if err := s.fillFromCLI(envFallback(cfg.Context, "METOR_CI_CONTEXT"), envFallback(cfg.ConfigPath, "METOR_CI_CONFIG")); err != nil {
		resp.Diagnostics.AddError("Failed to read the metor-ci CLI config", err.Error())
		return
	}
	if s.project == "" {
		s.project = "default"
	}

	if s.endpoint == "" {
		resp.Diagnostics.AddAttributeError(
			path.Root("endpoint"),
			"Missing metor-ci endpoint",
			"Set `endpoint` in the provider configuration, export METOR_CI_API_URL, or select a metor-ci CLI context (`metor-ci auth login`).",
		)
	}
	if s.token == "" {
		resp.Diagnostics.AddAttributeError(
			path.Root("token"),
			"Missing metor-ci token",
			"Set `token` in the provider configuration, export METOR_CI_TOKEN, or sign in with `metor-ci auth login`.",
		)
	}
	if resp.Diagnostics.HasError() {
		return
	}
	c, err := client.New(client.Config{
		Endpoint:   s.endpoint,
		Token:      s.token,
		CACertPath: s.caCertPath,
		CACertPEM:  s.caCertPEM,
	})
	if err != nil {
		resp.Diagnostics.AddError("Failed to initialize metor-ci client", err.Error())
		return
	}

	info, err := c.GetServerInfo(ctx)
	if err != nil {
		resp.Diagnostics.AddError("Failed to reach metor-ci", fmt.Sprintf("GET /api/v1/info on %s: %s", s.endpoint, err))
		return
	}
	if info.APIVersion != APIVersion {
		resp.Diagnostics.AddError(
			"Unsupported metor-ci API version",
			fmt.Sprintf("The server at %s speaks API version %d; this provider (%s) speaks version %d. Use a provider release made for this server.", s.endpoint, info.APIVersion, p.version, APIVersion),
		)
		return
	}

	data := &ProviderData{
		Client:         c,
		DefaultProject: s.project,
	}
	resp.DataSourceData = data
	resp.ResourceData = data
}

func (p *mciProvider) Resources(_ context.Context) []func() resource.Resource {
	return []func() resource.Resource{
		NewProjectResource,
		NewQueueResource,
		NewJobSpecResource,
		NewWebhookResource,
		NewIdentityProviderResource,
		NewRoleBindingResource,
	}
}

func (p *mciProvider) DataSources(_ context.Context) []func() datasource.DataSource {
	return []func() datasource.DataSource{
		NewServerInfoDataSource,
		NewOIDCConfigDataSource,
		NewProjectDataSource,
	}
}

func envFallback(v types.String, envKey string) string {
	if !v.IsNull() && !v.IsUnknown() && v.ValueString() != "" {
		return v.ValueString()
	}
	return os.Getenv(envKey)
}

// settings are the connection settings Configure resolves: attribute, then environment, then
// the metor-ci CLI's context.
type settings struct {
	endpoint   string
	token      string
	project    string
	caCertPath string
	caCertPEM  string
}

// fillFromCLI fills the unset settings from a metor-ci CLI context, selected as the CLI
// selects one (cliconfig.Config.Select). The config file is read only when a context is named
// or the endpoint or token is unset, so a provider configured completely never depends on it.
func (s *settings) fillFromCLI(contextName, configPath string) error {
	if contextName == "" && s.endpoint != "" && s.token != "" {
		return nil
	}
	cfg, err := cliconfig.Load(configPath)
	if err != nil {
		return err
	}
	c, ok, err := cfg.Select(contextName, s.endpoint)
	if err != nil || !ok {
		return err
	}
	if s.endpoint == "" {
		s.endpoint = c.APIURL
	}
	if s.token == "" {
		if s.token, err = c.BearerToken(); err != nil {
			return fmt.Errorf("context in %s: %w", cfg.Path, err)
		}
	}
	if s.project == "" {
		s.project = c.Project
	}
	if s.caCertPath == "" && s.caCertPEM == "" {
		s.caCertPEM = c.CACertPEM
		if s.caCertPEM == "" {
			s.caCertPath = cliconfig.ExpandTilde(c.CACert)
		}
	}
	return nil
}
