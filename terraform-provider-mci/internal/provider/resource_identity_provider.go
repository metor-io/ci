package provider

import (
	"context"
	"fmt"
	"net/url"
	"strconv"

	"github.com/hashicorp/terraform-plugin-framework-validators/int64validator"
	"github.com/hashicorp/terraform-plugin-framework-validators/objectvalidator"
	"github.com/hashicorp/terraform-plugin-framework-validators/stringvalidator"
	"github.com/hashicorp/terraform-plugin-framework/diag"
	"github.com/hashicorp/terraform-plugin-framework/path"
	"github.com/hashicorp/terraform-plugin-framework/resource"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/booldefault"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/int64planmodifier"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/planmodifier"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/stringplanmodifier"
	"github.com/hashicorp/terraform-plugin-framework/schema/validator"
	"github.com/hashicorp/terraform-plugin-framework/types"
	"github.com/metor-io/terraform-provider-mci/internal/client"
)

var (
	_ resource.Resource                = &identityProviderResource{}
	_ resource.ResourceWithConfigure   = &identityProviderResource{}
	_ resource.ResourceWithImportState = &identityProviderResource{}
)

type identityProviderResource struct {
	data *ProviderData
}

type oidcProviderModel struct {
	Issuer      types.String `tfsdk:"issuer"`
	GroupsClaim types.String `tfsdk:"groups_claim"`
}

type entraProviderModel struct {
	Tenant    types.String `tfsdk:"tenant"`
	Authority types.String `tfsdk:"authority"`
	GraphURL  types.String `tfsdk:"graph_url"`
}

type githubProviderModel struct {
	APIURL types.String `tfsdk:"api_url"`
}

type identityProviderResourceModel struct {
	ID              types.Int64          `tfsdk:"id"`
	Name            types.String         `tfsdk:"name"`
	DisplayName     types.String         `tfsdk:"display_name"`
	ClientID        types.String         `tfsdk:"client_id"`
	Enabled         types.Bool           `tfsdk:"enabled"`
	ExtraScopes     types.List           `tfsdk:"extra_scopes"`
	DefaultGrant    *grantModel          `tfsdk:"default_grant"`
	OIDC            *oidcProviderModel   `tfsdk:"oidc"`
	Entra           *entraProviderModel  `tfsdk:"entra"`
	Github          *githubProviderModel `tfsdk:"github"`
	SecretWO        types.String         `tfsdk:"secret_wo"`
	SecretWOVersion types.Int64          `tfsdk:"secret_wo_version"`
	CallbackPath    types.String         `tfsdk:"callback_path"`
	SecretSet       types.Bool           `tfsdk:"secret_set"`
	SecretSetAt     types.String         `tfsdk:"secret_set_at"`
	Version         types.Int64          `tfsdk:"version"`
	CreatedAt       types.String         `tfsdk:"created_at"`
	UpdatedAt       types.String         `tfsdk:"updated_at"`
}

func NewIdentityProviderResource() resource.Resource {
	return &identityProviderResource{}
}

func (r *identityProviderResource) Metadata(_ context.Context, req resource.MetadataRequest, resp *resource.MetadataResponse) {
	resp.TypeName = req.ProviderTypeName + "_identity_provider"
}

func (r *identityProviderResource) Schema(_ context.Context, _ resource.SchemaRequest, resp *resource.SchemaResponse) {
	resp.Schema = schema.Schema{
		Description: "Manages an OIDC, Microsoft Entra, or GitHub identity provider for metor-ci sign-in.",
		Attributes: map[string]schema.Attribute{
			"id": schema.Int64Attribute{
				Computed:      true,
				PlanModifiers: []planmodifier.Int64{int64planmodifier.UseStateForUnknown()},
			},
			"name": schema.StringAttribute{
				Required:      true,
				Description:   "Provider name and path segment of `/auth/{name}/callback`. Cannot be renamed.",
				PlanModifiers: []planmodifier.String{stringplanmodifier.RequiresReplace()},
			},
			"display_name": schema.StringAttribute{
				Required:    true,
				Description: "Label shown on the sign-in button.",
			},
			"client_id": schema.StringAttribute{
				Required:    true,
				Description: "OAuth client ID registered with the provider.",
			},
			"enabled": schema.BoolAttribute{
				Description: "Whether the login page offers this provider. Defaults to true.",
				Optional:    true,
				Computed:    true,
				Default:     booldefault.StaticBool(true),
			},
			"extra_scopes": schema.ListAttribute{
				Optional:    true,
				ElementType: types.StringType,
				Description: "Additional OAuth scopes requested on top of the kind's defaults.",
			},
			"default_grant": grantSchemaAttribute(false, "Optional grant applied to every user authenticated by this provider."),
			"oidc": schema.SingleNestedAttribute{
				Optional:    true,
				Description: "Generic OpenID Connect provider with discovery.",
				Validators: []validator.Object{
					objectvalidator.ExactlyOneOf(path.MatchRoot("entra"), path.MatchRoot("github")),
				},
				Attributes: map[string]schema.Attribute{
					"issuer":       schema.StringAttribute{Required: true, Description: "The issuer URL, whose /.well-known/openid-configuration the server reads."},
					"groups_claim": schema.StringAttribute{Optional: true, Description: "ID token claim that lists the user's groups, for `group` role bindings."},
				},
			},
			"entra": schema.SingleNestedAttribute{
				Optional:    true,
				Description: "Microsoft Entra ID (single tenant).",
				Attributes: map[string]schema.Attribute{
					"tenant":    schema.StringAttribute{Required: true, Description: "Entra tenant GUID."},
					"authority": schema.StringAttribute{Optional: true, Description: "Login authority, for national clouds. Defaults to https://login.microsoftonline.com."},
					"graph_url": schema.StringAttribute{Optional: true, Description: "Microsoft Graph base URL, for national clouds, used to read group membership."},
				},
			},
			"github": schema.SingleNestedAttribute{
				Optional:    true,
				Description: "GitHub OAuth2 provider.",
				Attributes: map[string]schema.Attribute{
					"api_url": schema.StringAttribute{Optional: true, Description: "REST API root for GitHub Enterprise Server."},
				},
			},
			"secret_wo": schema.StringAttribute{
				Optional:    true,
				WriteOnly:   true,
				Description: "Write-only OAuth client secret sent via PUT /identity_providers/{ref}/secret. Never stored in state.",
				Validators: []validator.String{
					stringvalidator.AlsoRequires(path.MatchRoot("secret_wo_version")),
				},
			},
			"secret_wo_version": schema.Int64Attribute{
				Optional:    true,
				Description: "Increment to rotate `secret_wo`. Omit both to clear the stored secret.",
				Validators:  []validator.Int64{int64validator.AtLeast(1)},
			},
			"callback_path": schema.StringAttribute{
				Computed:    true,
				Description: "Callback path below the server's public URL: `/auth/{name}/callback`.",
			},
			"secret_set":    schema.BoolAttribute{Description: "Whether the server holds a secret.", Computed: true},
			"secret_set_at": schema.StringAttribute{Description: "When the secret was last set (RFC 3339).", Computed: true},
			"version":       schema.Int64Attribute{Description: "The object's version on the server, which updates send as If-Match so a concurrent change is detected.", Computed: true},
			"created_at":    schema.StringAttribute{Description: "When the object was created (RFC 3339).", Computed: true, PlanModifiers: []planmodifier.String{stringplanmodifier.UseStateForUnknown()}},
			"updated_at":    schema.StringAttribute{Description: "When the object last changed (RFC 3339).", Computed: true},
		},
	}
}

func (r *identityProviderResource) Configure(_ context.Context, req resource.ConfigureRequest, resp *resource.ConfigureResponse) {
	r.data = configureProviderData(req.ProviderData, &resp.Diagnostics)
}

func (r *identityProviderResource) Create(ctx context.Context, req resource.CreateRequest, resp *resource.CreateResponse) {
	var plan, cfg identityProviderResourceModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &plan)...)
	resp.Diagnostics.Append(req.Config.Get(ctx, &cfg)...)
	if resp.Diagnostics.HasError() {
		return
	}

	createReq, ok := identityProviderCreateFromModel(ctx, &plan, &resp.Diagnostics)
	if !ok || resp.Diagnostics.HasError() {
		return
	}

	created, err := r.data.Client.CreateIdentityProvider(ctx, createReq)
	if err != nil {
		resp.Diagnostics.AddError("Failed to create identity provider", err.Error())
		return
	}

	wantRightsNull := plan.DefaultGrant == nil || plan.DefaultGrant.Rights.IsNull()
	wantScopesNull := plan.ExtraScopes.IsNull()
	state := identityProviderToModel(ctx, created, wantRightsNull, wantScopesNull, plan.SecretWOVersion, &resp.Diagnostics)
	if resp.Diagnostics.HasError() {
		return
	}
	resp.Diagnostics.Append(resp.State.Set(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}

	if !cfg.SecretWO.IsNull() && !cfg.SecretWO.IsUnknown() {
		updated, err := r.data.Client.SetIdentityProviderSecret(ctx, created.ID, cfg.SecretWO.ValueString())
		if err != nil {
			resp.Diagnostics.AddError("Identity provider created, but failed to set client secret", err.Error())
			return
		}
		state = identityProviderToModel(ctx, updated, wantRightsNull, wantScopesNull, plan.SecretWOVersion, &resp.Diagnostics)
		resp.Diagnostics.Append(resp.State.Set(ctx, &state)...)
	}
}

func (r *identityProviderResource) Read(ctx context.Context, req resource.ReadRequest, resp *resource.ReadResponse) {
	var state identityProviderResourceModel
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}

	p, err := r.data.Client.GetIdentityProvider(ctx, strconv.FormatInt(state.ID.ValueInt64(), 10))
	if client.IsNotFound(err) {
		resp.State.RemoveResource(ctx)
		return
	}
	if err != nil {
		resp.Diagnostics.AddError("Failed to read identity provider", err.Error())
		return
	}

	wantRightsNull := state.DefaultGrant == nil || state.DefaultGrant.Rights.IsNull()
	wantScopesNull := state.ExtraScopes.IsNull()
	next := identityProviderToModel(ctx, p, wantRightsNull, wantScopesNull, state.SecretWOVersion, &resp.Diagnostics)
	if resp.Diagnostics.HasError() {
		return
	}
	resp.Diagnostics.Append(resp.State.Set(ctx, &next)...)
}

func (r *identityProviderResource) Update(ctx context.Context, req resource.UpdateRequest, resp *resource.UpdateResponse) {
	var plan, state, cfg identityProviderResourceModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &plan)...)
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	resp.Diagnostics.Append(req.Config.Get(ctx, &cfg)...)
	if resp.Diagnostics.HasError() {
		return
	}

	createReq, ok := identityProviderCreateFromModel(ctx, &plan, &resp.Diagnostics)
	if !ok || resp.Diagnostics.HasError() {
		return
	}

	updated, err := r.data.Client.UpdateIdentityProvider(ctx, state.ID.ValueInt64(), client.PutIdentityProvider{
		Kind:         createReq.Kind,
		Issuer:       createReq.Issuer,
		GroupsClaim:  createReq.GroupsClaim,
		Tenant:       createReq.Tenant,
		Authority:    createReq.Authority,
		GraphURL:     createReq.GraphURL,
		APIURL:       createReq.APIURL,
		DisplayName:  createReq.DisplayName,
		ClientID:     createReq.ClientID,
		Enabled:      createReq.Enabled,
		DefaultGrant: createReq.DefaultGrant,
		ExtraScopes:  createReq.ExtraScopes,
	})
	if err != nil {
		resp.Diagnostics.AddError("Failed to update identity provider", err.Error())
		return
	}

	if !plan.SecretWOVersion.Equal(state.SecretWOVersion) {
		if plan.SecretWOVersion.IsNull() {
			updated, err = r.data.Client.DeleteIdentityProviderSecret(ctx, state.ID.ValueInt64())
			if err != nil {
				resp.Diagnostics.AddError("Failed to clear identity provider secret", err.Error())
				return
			}
		} else if !cfg.SecretWO.IsNull() && !cfg.SecretWO.IsUnknown() {
			updated, err = r.data.Client.SetIdentityProviderSecret(ctx, state.ID.ValueInt64(), cfg.SecretWO.ValueString())
			if err != nil {
				resp.Diagnostics.AddError("Failed to rotate identity provider secret", err.Error())
				return
			}
		}
	}

	wantRightsNull := plan.DefaultGrant == nil || plan.DefaultGrant.Rights.IsNull()
	wantScopesNull := plan.ExtraScopes.IsNull()
	next := identityProviderToModel(ctx, updated, wantRightsNull, wantScopesNull, plan.SecretWOVersion, &resp.Diagnostics)
	if resp.Diagnostics.HasError() {
		return
	}
	resp.Diagnostics.Append(resp.State.Set(ctx, &next)...)
}

func (r *identityProviderResource) Delete(ctx context.Context, req resource.DeleteRequest, resp *resource.DeleteResponse) {
	var state identityProviderResourceModel
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}

	if err := r.data.Client.DeleteIdentityProvider(ctx, state.ID.ValueInt64()); err != nil && !client.IsNotFound(err) {
		resp.Diagnostics.AddError("Failed to delete identity provider", err.Error())
	}
}

func (r *identityProviderResource) ImportState(ctx context.Context, req resource.ImportStateRequest, resp *resource.ImportStateResponse) {
	p, err := r.data.Client.GetIdentityProvider(ctx, req.ID)
	if err != nil {
		resp.Diagnostics.AddError("Failed to import identity provider", err.Error())
		return
	}
	state := identityProviderToModel(ctx, p, true, len(p.ExtraScopes) == 0, types.Int64Null(), &resp.Diagnostics)
	if resp.Diagnostics.HasError() {
		return
	}
	resp.Diagnostics.Append(resp.State.Set(ctx, &state)...)
}

func identityProviderCreateFromModel(ctx context.Context, m *identityProviderResourceModel, diags *diag.Diagnostics) (client.CreateIdentityProvider, bool) {
	var scopes []string
	if !m.ExtraScopes.IsNull() && !m.ExtraScopes.IsUnknown() {
		diags.Append(m.ExtraScopes.ElementsAs(ctx, &scopes, false)...)
		if diags.HasError() {
			return client.CreateIdentityProvider{}, false
		}
	}
	req := client.CreateIdentityProvider{
		Name:         m.Name.ValueString(),
		DisplayName:  m.DisplayName.ValueString(),
		ClientID:     m.ClientID.ValueString(),
		Enabled:      m.Enabled.ValueBool(),
		DefaultGrant: grantToAPI(ctx, m.DefaultGrant, diags),
		ExtraScopes:  scopes,
	}
	switch {
	case m.OIDC != nil:
		req.Kind = "oidc"
		req.Issuer = stringPtr(m.OIDC.Issuer)
		req.GroupsClaim = stringPtr(m.OIDC.GroupsClaim)
	case m.Entra != nil:
		req.Kind = "entra"
		req.Tenant = stringPtr(m.Entra.Tenant)
		req.Authority = stringPtr(m.Entra.Authority)
		req.GraphURL = stringPtr(m.Entra.GraphURL)
	case m.Github != nil:
		req.Kind = "github"
		req.APIURL = stringPtr(m.Github.APIURL)
	default:
		diags.AddError("Missing provider kind", "Specify exactly one of `oidc`, `entra`, or `github`.")
		return client.CreateIdentityProvider{}, false
	}
	return req, true
}

func identityProviderToModel(
	ctx context.Context,
	p *client.IdentityProvider,
	wantRightsNull bool,
	wantScopesNull bool,
	secretVersion types.Int64,
	diags *diag.Diagnostics,
) identityProviderResourceModel {
	scopes := types.ListNull(types.StringType)
	if len(p.ExtraScopes) > 0 || !wantScopesNull {
		var d diag.Diagnostics
		scopes, d = types.ListValueFrom(ctx, types.StringType, p.ExtraScopes)
		diags.Append(d...)
	}

	m := identityProviderResourceModel{
		ID:              types.Int64Value(p.ID),
		Name:            types.StringValue(p.Name),
		DisplayName:     types.StringValue(p.DisplayName),
		ClientID:        types.StringValue(p.ClientID),
		Enabled:         types.BoolValue(p.Enabled),
		ExtraScopes:     scopes,
		DefaultGrant:    grantFromAPI(ctx, p.DefaultGrant, wantRightsNull, diags),
		SecretWO:        types.StringNull(),
		SecretWOVersion: secretVersion,
		CallbackPath:    types.StringValue(fmt.Sprintf("/auth/%s/callback", url.PathEscape(p.Name))),
		SecretSet:       types.BoolValue(p.Derived.SecretSet),
		SecretSetAt:     stringVal(p.SecretSetAt),
		Version:         types.Int64Value(p.Version),
		CreatedAt:       types.StringValue(p.CreatedAt),
		UpdatedAt:       types.StringValue(p.UpdatedAt),
	}

	switch p.Kind {
	case "oidc":
		m.OIDC = &oidcProviderModel{
			Issuer:      stringVal(p.Issuer),
			GroupsClaim: stringVal(p.GroupsClaim),
		}
	case "entra":
		m.Entra = &entraProviderModel{
			Tenant:    stringVal(p.Tenant),
			Authority: stringVal(p.Authority),
			GraphURL:  stringVal(p.GraphURL),
		}
	case "github":
		m.Github = &githubProviderModel{
			APIURL: stringVal(p.APIURL),
		}
	}
	return m
}
