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
				Description: "Base URL of the metor-ci server (e.g. https://ci.metor.io). Defaults to METOR_CI_API_URL.",
			},
			"token": schema.StringAttribute{
				Optional:    true,
				Sensitive:   true,
				Description: "Bearer token (typically an admin Biscuit token). Defaults to METOR_CI_TOKEN.",
			},
			"default_project": schema.StringAttribute{
				Optional:    true,
				Description: "Default project name for project-scoped resources. Defaults to METOR_CI_PROJECT or \"default\".",
			},
			"ca_cert": schema.StringAttribute{
				Optional:    true,
				Description: "Path to a PEM file of additional trusted CAs.",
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

	endpoint := envFallback(cfg.Endpoint, "METOR_CI_API_URL")
	token := envFallback(cfg.Token, "METOR_CI_TOKEN")
	defaultProject := envFallback(cfg.DefaultProject, "METOR_CI_PROJECT")
	if defaultProject == "" {
		defaultProject = "default"
	}

	if endpoint == "" {
		resp.Diagnostics.AddAttributeError(
			path.Root("endpoint"),
			"Missing metor-ci endpoint",
			"Set `endpoint` in the provider configuration or export METOR_CI_API_URL.",
		)
	}
	if token == "" {
		resp.Diagnostics.AddAttributeError(
			path.Root("token"),
			"Missing metor-ci token",
			"Set `token` in the provider configuration or export METOR_CI_TOKEN.",
		)
	}
	if resp.Diagnostics.HasError() {
		return
	}

	c, err := client.New(client.Config{
		Endpoint:   endpoint,
		Token:      token,
		CACertPath: cfg.CACert.ValueString(),
		CACertPEM:  cfg.CACertPEM.ValueString(),
	})
	if err != nil {
		resp.Diagnostics.AddError("Failed to initialize metor-ci client", err.Error())
		return
	}

	info, err := c.GetServerInfo(ctx)
	if err != nil {
		resp.Diagnostics.AddError("Failed to reach metor-ci", fmt.Sprintf("GET /api/v1/info on %s: %s", endpoint, err))
		return
	}
	if info.APIVersion != APIVersion {
		resp.Diagnostics.AddError(
			"Unsupported metor-ci API version",
			fmt.Sprintf("The server at %s speaks API version %d; this provider (%s) speaks version %d. Use a provider release made for this server.", endpoint, info.APIVersion, p.version, APIVersion),
		)
		return
	}

	data := &ProviderData{
		Client:         c,
		DefaultProject: defaultProject,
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
