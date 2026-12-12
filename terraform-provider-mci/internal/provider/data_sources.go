package provider

import (
	"context"

	"github.com/hashicorp/terraform-plugin-framework-jsontypes/jsontypes"
	"github.com/hashicorp/terraform-plugin-framework/datasource"
	"github.com/hashicorp/terraform-plugin-framework/datasource/schema"
	"github.com/hashicorp/terraform-plugin-framework/types"
)

// ---------- mci_server_info ----------

var _ datasource.DataSource = &serverInfoDataSource{}

type serverInfoDataSource struct {
	data *ProviderData
}

type serverInfoModel struct {
	APIVersion           types.Int64  `tfsdk:"api_version"`
	ServerVersion        types.String `tfsdk:"server_version"`
	RunnerStaleAfterSecs types.Int64  `tfsdk:"runner_stale_after_secs"`
	EventRetentionHours  types.Int64  `tfsdk:"event_retention_hours"`
	PublicURL            types.String `tfsdk:"public_url"`
	TokenExpiresAt       types.String `tfsdk:"token_expires_at"`
}

func NewServerInfoDataSource() datasource.DataSource {
	return &serverInfoDataSource{}
}

func (d *serverInfoDataSource) Metadata(_ context.Context, req datasource.MetadataRequest, resp *datasource.MetadataResponse) {
	resp.TypeName = req.ProviderTypeName + "_server_info"
}

func (d *serverInfoDataSource) Schema(_ context.Context, _ datasource.SchemaRequest, resp *datasource.SchemaResponse) {
	resp.Schema = schema.Schema{
		Description: "Reads server metadata from GET /api/v1/info.",
		Attributes: map[string]schema.Attribute{
			"api_version":             schema.Int64Attribute{Computed: true, Description: "The API version the server speaks."},
			"server_version":          schema.StringAttribute{Computed: true, Description: "The server's release version."},
			"runner_stale_after_secs": schema.Int64Attribute{Computed: true, Description: "Seconds after which a runner that hasn't been seen counts as offline."},
			"event_retention_hours":   schema.Int64Attribute{Computed: true, Description: "Hours the server keeps events; a watch resuming from before that must resync."},
			"public_url":              schema.StringAttribute{Computed: true, Description: "The server's public URL, if configured; webhook and sign-in callback URLs start with it."},
			"token_expires_at":        schema.StringAttribute{Computed: true, Description: "When the provider's token expires (RFC 3339), or null if it doesn't."},
		},
	}
}

func (d *serverInfoDataSource) Configure(_ context.Context, req datasource.ConfigureRequest, resp *datasource.ConfigureResponse) {
	d.data = configureProviderData(req.ProviderData, &resp.Diagnostics)
}

func (d *serverInfoDataSource) Read(ctx context.Context, _ datasource.ReadRequest, resp *datasource.ReadResponse) {
	info, err := d.data.Client.GetServerInfo(ctx)
	if err != nil {
		resp.Diagnostics.AddError("Failed to read server info", err.Error())
		return
	}
	state := serverInfoModel{
		APIVersion:           types.Int64Value(int64(info.APIVersion)),
		ServerVersion:        types.StringValue(info.ServerVersion),
		RunnerStaleAfterSecs: types.Int64Value(int64(info.RunnerStaleAfterSecs)),
		EventRetentionHours:  types.Int64Value(int64(info.EventRetentionHours)),
		PublicURL:            stringVal(info.PublicURL),
		TokenExpiresAt:       stringVal(info.TokenExpiresAt),
	}
	resp.Diagnostics.Append(resp.State.Set(ctx, &state)...)
}

// ---------- mci_oidc_config ----------

var _ datasource.DataSource = &oidcConfigDataSource{}

type oidcConfigDataSource struct {
	data *ProviderData
}

type oidcConfigModel struct {
	Issuer          types.String         `tfsdk:"issuer"`
	JWKSURI         types.String         `tfsdk:"jwks_uri"`
	JWKSJSON        jsontypes.Normalized `tfsdk:"jwks_json"`
	ClaimsSupported types.List           `tfsdk:"claims_supported"`
	SigningAlgs     types.List           `tfsdk:"signing_algs"`
}

func NewOIDCConfigDataSource() datasource.DataSource {
	return &oidcConfigDataSource{}
}

func (d *oidcConfigDataSource) Metadata(_ context.Context, req datasource.MetadataRequest, resp *datasource.MetadataResponse) {
	resp.TypeName = req.ProviderTypeName + "_oidc_config"
}

func (d *oidcConfigDataSource) Schema(_ context.Context, _ datasource.SchemaRequest, resp *datasource.SchemaResponse) {
	resp.Schema = schema.Schema{
		Description: "Reads the server's OIDC ID token discovery document and JWKS for wiring cloud IAM federation.",
		Attributes: map[string]schema.Attribute{
			"issuer":           schema.StringAttribute{Computed: true, Description: "The `iss` of job ID tokens, which a cloud provider's federation trusts."},
			"jwks_uri":         schema.StringAttribute{Computed: true, Description: "URL of the keys that sign job ID tokens."},
			"jwks_json":        schema.StringAttribute{CustomType: jsontypes.NormalizedType{}, Computed: true, Description: "The key set itself, as JSON, for providers that take keys inline."},
			"claims_supported": schema.ListAttribute{ElementType: types.StringType, Computed: true, Description: "Claims job ID tokens carry, for writing trust conditions."},
			"signing_algs":     schema.ListAttribute{ElementType: types.StringType, Computed: true, Description: "Algorithms the server signs job ID tokens with."},
		},
	}
}

func (d *oidcConfigDataSource) Configure(_ context.Context, req datasource.ConfigureRequest, resp *datasource.ConfigureResponse) {
	d.data = configureProviderData(req.ProviderData, &resp.Diagnostics)
}

func (d *oidcConfigDataSource) Read(ctx context.Context, _ datasource.ReadRequest, resp *datasource.ReadResponse) {
	cfg, err := d.data.Client.GetOpenIDConfiguration(ctx)
	if err != nil {
		resp.Diagnostics.AddError("Failed to read OpenID configuration", err.Error())
		return
	}
	jwks, err := d.data.Client.GetJWKS(ctx)
	if err != nil {
		resp.Diagnostics.AddError("Failed to read JWKS", err.Error())
		return
	}
	claims, diags := types.ListValueFrom(ctx, types.StringType, cfg.ClaimsSupported)
	resp.Diagnostics.Append(diags...)
	algs, diags := types.ListValueFrom(ctx, types.StringType, cfg.IDTokenSigningAlgValuesSupported)
	resp.Diagnostics.Append(diags...)
	if resp.Diagnostics.HasError() {
		return
	}

	state := oidcConfigModel{
		Issuer:          types.StringValue(cfg.Issuer),
		JWKSURI:         types.StringValue(cfg.JWKSURI),
		JWKSJSON:        jsontypes.NewNormalizedValue(string(jwks)),
		ClaimsSupported: claims,
		SigningAlgs:     algs,
	}
	resp.Diagnostics.Append(resp.State.Set(ctx, &state)...)
}

// ---------- mci_project (data source) ----------

var _ datasource.DataSource = &projectDataSource{}

type projectDataSource struct {
	data *ProviderData
}

func NewProjectDataSource() datasource.DataSource {
	return &projectDataSource{}
}

func (d *projectDataSource) Metadata(_ context.Context, req datasource.MetadataRequest, resp *datasource.MetadataResponse) {
	resp.TypeName = req.ProviderTypeName + "_project"
}

func (d *projectDataSource) Schema(_ context.Context, _ datasource.SchemaRequest, resp *datasource.SchemaResponse) {
	resp.Schema = schema.Schema{
		Description: "Looks up an existing metor-ci project by name (e.g. the built-in `default` project).",
		Attributes: map[string]schema.Attribute{
			"id":            schema.Int64Attribute{Computed: true, Description: "Numeric project ID."},
			"name":          schema.StringAttribute{Required: true, Description: "Project name to look up."},
			"description":   schema.StringAttribute{Computed: true, Description: "The project's description."},
			"metadata_json": schema.StringAttribute{CustomType: jsontypes.NormalizedType{}, Computed: true, Description: "Project metadata as a JSON object."},
			"id_token_sub":  schema.ListAttribute{ElementType: types.StringType, Computed: true, Description: "Claims joined into the `sub` of this project's job ID tokens."},
			"version":       schema.Int64Attribute{Description: "The object's version on the server, which updates send as If-Match so a concurrent change is detected.", Computed: true},
			"created_at":    schema.StringAttribute{Description: "When the object was created (RFC 3339).", Computed: true},
			"updated_at":    schema.StringAttribute{Description: "When the object last changed (RFC 3339).", Computed: true},
		},
	}
}

func (d *projectDataSource) Configure(_ context.Context, req datasource.ConfigureRequest, resp *datasource.ConfigureResponse) {
	d.data = configureProviderData(req.ProviderData, &resp.Diagnostics)
}

func (d *projectDataSource) Read(ctx context.Context, req datasource.ReadRequest, resp *datasource.ReadResponse) {
	var cfg projectResourceModel
	resp.Diagnostics.Append(req.Config.Get(ctx, &cfg)...)
	if resp.Diagnostics.HasError() {
		return
	}
	p, err := d.data.Client.GetProject(ctx, cfg.Name.ValueString())
	if err != nil {
		resp.Diagnostics.AddError("Failed to read project", err.Error())
		return
	}
	state := projectToModel(ctx, p, &resp.Diagnostics)
	if resp.Diagnostics.HasError() {
		return
	}
	resp.Diagnostics.Append(resp.State.Set(ctx, &state)...)
}
