package provider

import (
	"context"
	"fmt"
	"net/url"

	"github.com/hashicorp/terraform-plugin-framework-validators/int64validator"
	"github.com/hashicorp/terraform-plugin-framework-validators/objectvalidator"
	"github.com/hashicorp/terraform-plugin-framework-validators/stringvalidator"
	"github.com/hashicorp/terraform-plugin-framework/diag"
	"github.com/hashicorp/terraform-plugin-framework/path"
	"github.com/hashicorp/terraform-plugin-framework/resource"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/int64planmodifier"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/planmodifier"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/stringdefault"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/stringplanmodifier"
	"github.com/hashicorp/terraform-plugin-framework/schema/validator"
	"github.com/hashicorp/terraform-plugin-framework/types"
	"github.com/metor-io/terraform-provider-mci/internal/client"
)

var (
	_ resource.Resource                = &webhookResource{}
	_ resource.ResourceWithConfigure   = &webhookResource{}
	_ resource.ResourceWithImportState = &webhookResource{}
)

type webhookResource struct {
	data *ProviderData
}

type webhookEmptyModel struct{}

type webhookTokenVerifyModel struct {
	Header types.String `tfsdk:"header"`
}

type webhookHMACVerifyModel struct {
	Header types.String `tfsdk:"header"`
	Prefix types.String `tfsdk:"prefix"`
}

type webhookVerifyModel struct {
	None       *webhookEmptyModel       `tfsdk:"none"`
	Github     *webhookEmptyModel       `tfsdk:"github"`
	Gitlab     *webhookEmptyModel       `tfsdk:"gitlab"`
	Token      *webhookTokenVerifyModel `tfsdk:"token"`
	HMACSHA256 *webhookHMACVerifyModel  `tfsdk:"hmac_sha256"`
}

type webhookResourceModel struct {
	ID              types.Int64         `tfsdk:"id"`
	Project         types.String        `tfsdk:"project"`
	Name            types.String        `tfsdk:"name"`
	SpecID          types.Int64         `tfsdk:"spec_id"`
	Args            types.String        `tfsdk:"args"`
	When            types.String        `tfsdk:"when"`
	BodyFormat      types.String        `tfsdk:"body_format"`
	Verify          *webhookVerifyModel `tfsdk:"verify"`
	SecretWO        types.String        `tfsdk:"secret_wo"`
	SecretWOVersion types.Int64         `tfsdk:"secret_wo_version"`
	HookPath        types.String        `tfsdk:"hook_path"`
	SecretSet       types.Bool          `tfsdk:"secret_set"`
	SecretSetAt     types.String        `tfsdk:"secret_set_at"`
	Version         types.Int64         `tfsdk:"version"`
	CreatedAt       types.String        `tfsdk:"created_at"`
	UpdatedAt       types.String        `tfsdk:"updated_at"`
}

func NewWebhookResource() resource.Resource {
	return &webhookResource{}
}

func (r *webhookResource) Metadata(_ context.Context, req resource.MetadataRequest, resp *resource.MetadataResponse) {
	resp.TypeName = req.ProviderTypeName + "_webhook"
}

func (r *webhookResource) Schema(_ context.Context, _ resource.SchemaRequest, resp *resource.SchemaResponse) {
	resp.Schema = schema.Schema{
		Description: "Manages a metor-ci webhook trigger for a JobSpec.",
		Attributes: map[string]schema.Attribute{
			"id": schema.Int64Attribute{
				Computed:      true,
				PlanModifiers: []planmodifier.Int64{int64planmodifier.UseStateForUnknown()},
			},
			"project": schema.StringAttribute{
				Optional:    true,
				Computed:    true,
				Description: "Project name. Defaults to the provider's `default_project`.",
				PlanModifiers: []planmodifier.String{
					stringplanmodifier.UseStateForUnknown(),
					stringplanmodifier.RequiresReplace(),
				},
			},
			"name": schema.StringAttribute{
				Required:      true,
				Description:   "Webhook name, unique within its project. Cannot be renamed.",
				PlanModifiers: []planmodifier.String{stringplanmodifier.RequiresReplace()},
			},
			"spec_id": schema.Int64Attribute{
				Required:    true,
				Description: "Numeric ID of the JobSpec this webhook runs.",
			},
			"args": schema.StringAttribute{
				Optional:    true,
				Description: "Starlark expression producing a dict of arguments for the spec.",
			},
			"when": schema.StringAttribute{
				Optional:    true,
				Description: "Starlark predicate; deliveries where this is false are skipped.",
			},
			"body_format": schema.StringAttribute{
				Optional:    true,
				Computed:    true,
				Default:     stringdefault.StaticString("auto"),
				Description: "How delivery bodies are parsed: `auto`, `json`, `form`, or `text`.",
				Validators:  []validator.String{stringvalidator.OneOf("auto", "json", "form", "text")},
			},
			"verify": schema.SingleNestedAttribute{
				Optional:    true,
				Description: "How incoming deliveries are authenticated. Omit for unauthenticated (`none`).",
				Attributes: map[string]schema.Attribute{
					"none": schema.SingleNestedAttribute{
						Optional:   true,
						Attributes: map[string]schema.Attribute{},
						Validators: []validator.Object{
							objectvalidator.ExactlyOneOf(
								path.MatchRelative().AtParent().AtName("github"),
								path.MatchRelative().AtParent().AtName("gitlab"),
								path.MatchRelative().AtParent().AtName("token"),
								path.MatchRelative().AtParent().AtName("hmac_sha256"),
							),
						},
					},
					"github": schema.SingleNestedAttribute{
						Optional:   true,
						Attributes: map[string]schema.Attribute{},
					},
					"gitlab": schema.SingleNestedAttribute{
						Optional:   true,
						Attributes: map[string]schema.Attribute{},
					},
					"token": schema.SingleNestedAttribute{
						Optional: true,
						Attributes: map[string]schema.Attribute{
							"header": schema.StringAttribute{Required: true, Description: "Request header that carries the token or signature."},
						},
					},
					"hmac_sha256": schema.SingleNestedAttribute{
						Optional: true,
						Attributes: map[string]schema.Attribute{
							"header": schema.StringAttribute{Required: true, Description: "Request header that carries the token or signature."},
							"prefix": schema.StringAttribute{Optional: true, Description: "Text before the signature in the header, such as `sha256=`."},
						},
					},
				},
			},
			"secret_wo": schema.StringAttribute{
				Optional:    true,
				WriteOnly:   true,
				Description: "Write-only webhook secret sent via PUT /webhooks/{ref}/secret. Never stored in state.",
				Validators: []validator.String{
					stringvalidator.AlsoRequires(path.MatchRoot("secret_wo_version")),
				},
			},
			"secret_wo_version": schema.Int64Attribute{
				Optional:    true,
				Description: "Increment to rotate `secret_wo`. Omit both to clear the stored secret.",
				Validators: []validator.Int64{
					int64validator.AtLeast(1),
				},
			},
			"hook_path": schema.StringAttribute{
				Computed:    true,
				Description: "Server path accepting deliveries: `/hooks/{project}/{name}`.",
			},
			"secret_set":    schema.BoolAttribute{Description: "Whether the server holds a secret.", Computed: true},
			"secret_set_at": schema.StringAttribute{Description: "When the secret was last set (RFC 3339).", Computed: true},
			"version":       schema.Int64Attribute{Description: "The object's version on the server, which updates send as If-Match so a concurrent change is detected.", Computed: true},
			"created_at":    schema.StringAttribute{Description: "When the object was created (RFC 3339).", Computed: true, PlanModifiers: []planmodifier.String{stringplanmodifier.UseStateForUnknown()}},
			"updated_at":    schema.StringAttribute{Description: "When the object last changed (RFC 3339).", Computed: true},
		},
	}
}

func (r *webhookResource) Configure(_ context.Context, req resource.ConfigureRequest, resp *resource.ConfigureResponse) {
	r.data = configureProviderData(req.ProviderData, &resp.Diagnostics)
}

func (r *webhookResource) Create(ctx context.Context, req resource.CreateRequest, resp *resource.CreateResponse) {
	var plan, cfg webhookResourceModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &plan)...)
	resp.Diagnostics.Append(req.Config.Get(ctx, &cfg)...)
	if resp.Diagnostics.HasError() {
		return
	}

	proj := resolveProject(plan.Project, r.data.DefaultProject)
	verify, ok := webhookVerifyToAPI(plan.Verify, &resp.Diagnostics)
	if !ok {
		return
	}

	created, err := r.data.Client.CreateWebhook(ctx, proj, client.CreateWebhook{
		Name:       plan.Name.ValueString(),
		Spec:       plan.SpecID.ValueInt64(),
		Args:       stringPtr(plan.Args),
		When:       stringPtr(plan.When),
		Verify:     verify,
		BodyFormat: plan.BodyFormat.ValueString(),
	})
	if err != nil {
		resp.Diagnostics.AddError("Failed to create webhook", err.Error())
		return
	}

	// Save state before setting the secret so a secret failure doesn't orphan the webhook.
	state := webhookToModel(created, proj, plan.Verify == nil, plan.SecretWOVersion)
	resp.Diagnostics.Append(resp.State.Set(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}

	if !cfg.SecretWO.IsNull() && !cfg.SecretWO.IsUnknown() {
		updated, err := r.data.Client.SetWebhookSecret(ctx, created.ID, cfg.SecretWO.ValueString())
		if err != nil {
			resp.Diagnostics.AddError("Webhook created, but failed to set secret", err.Error())
			return
		}
		state = webhookToModel(updated, proj, plan.Verify == nil, plan.SecretWOVersion)
		resp.Diagnostics.Append(resp.State.Set(ctx, &state)...)
	}
}

func (r *webhookResource) Read(ctx context.Context, req resource.ReadRequest, resp *resource.ReadResponse) {
	var state webhookResourceModel
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}

	hook, err := r.data.Client.GetWebhook(ctx, state.ID.ValueInt64())
	if client.IsNotFound(err) {
		resp.State.RemoveResource(ctx)
		return
	}
	if err != nil {
		resp.Diagnostics.AddError("Failed to read webhook", err.Error())
		return
	}

	next := webhookToModel(hook, state.Project.ValueString(), state.Verify == nil, state.SecretWOVersion)
	resp.Diagnostics.Append(resp.State.Set(ctx, &next)...)
}

func (r *webhookResource) Update(ctx context.Context, req resource.UpdateRequest, resp *resource.UpdateResponse) {
	var plan, state, cfg webhookResourceModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &plan)...)
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	resp.Diagnostics.Append(req.Config.Get(ctx, &cfg)...)
	if resp.Diagnostics.HasError() {
		return
	}

	verify, ok := webhookVerifyToAPI(plan.Verify, &resp.Diagnostics)
	if !ok {
		return
	}

	updated, err := r.data.Client.UpdateWebhook(
		ctx,
		state.ID.ValueInt64(),
		plan.SpecID.ValueInt64(),
		stringPtr(plan.Args),
		stringPtr(plan.When),
		verify,
		plan.BodyFormat.ValueString(),
	)
	if err != nil {
		resp.Diagnostics.AddError("Failed to update webhook", err.Error())
		return
	}

	secretVersionChanged := !plan.SecretWOVersion.Equal(state.SecretWOVersion)
	if secretVersionChanged {
		if plan.SecretWOVersion.IsNull() {
			updated, err = r.data.Client.DeleteWebhookSecret(ctx, state.ID.ValueInt64())
			if err != nil {
				resp.Diagnostics.AddError("Failed to clear webhook secret", err.Error())
				return
			}
		} else if !cfg.SecretWO.IsNull() && !cfg.SecretWO.IsUnknown() {
			updated, err = r.data.Client.SetWebhookSecret(ctx, state.ID.ValueInt64(), cfg.SecretWO.ValueString())
			if err != nil {
				resp.Diagnostics.AddError("Failed to rotate webhook secret", err.Error())
				return
			}
		}
	}

	next := webhookToModel(updated, state.Project.ValueString(), plan.Verify == nil, plan.SecretWOVersion)
	resp.Diagnostics.Append(resp.State.Set(ctx, &next)...)
}

func (r *webhookResource) Delete(ctx context.Context, req resource.DeleteRequest, resp *resource.DeleteResponse) {
	var state webhookResourceModel
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}

	if err := r.data.Client.DeleteWebhook(ctx, state.ID.ValueInt64()); err != nil && !client.IsNotFound(err) {
		resp.Diagnostics.AddError("Failed to delete webhook", err.Error())
	}
}

func (r *webhookResource) ImportState(ctx context.Context, req resource.ImportStateRequest, resp *resource.ImportStateResponse) {
	id, proj, name, err := parseScopedImport(req.ID)
	if err != nil {
		resp.Diagnostics.AddError("Invalid import ID", err.Error())
		return
	}
	var hook *client.Webhook
	if id != nil {
		hook, err = r.data.Client.GetWebhook(ctx, *id)
		if err == nil {
			proj = resolveProjectNameByID(ctx, r.data.Client, hook.Project, r.data.DefaultProject)
		}
	} else {
		hook, err = r.data.Client.GetWebhookByName(ctx, proj, name)
	}
	if err != nil {
		resp.Diagnostics.AddError("Failed to import webhook", err.Error())
		return
	}

	state := webhookToModel(hook, proj, hook.Verify.Kind == "none", types.Int64Null())
	resp.Diagnostics.Append(resp.State.Set(ctx, &state)...)
}

func webhookVerifyToAPI(v *webhookVerifyModel, diags *diag.Diagnostics) (client.WebhookVerify, bool) {
	if v == nil || v.None != nil {
		return client.WebhookVerify{Kind: "none"}, true
	}
	switch {
	case v.Github != nil:
		return client.WebhookVerify{Kind: "github"}, true
	case v.Gitlab != nil:
		return client.WebhookVerify{Kind: "gitlab"}, true
	case v.Token != nil:
		return client.WebhookVerify{Kind: "token", Header: stringPtr(v.Token.Header)}, true
	case v.HMACSHA256 != nil:
		return client.WebhookVerify{
			Kind:   "hmac_sha256",
			Header: stringPtr(v.HMACSHA256.Header),
			Prefix: stringPtr(v.HMACSHA256.Prefix),
		}, true
	default:
		diags.AddAttributeError(path.Root("verify"), "Invalid verify block", "Set one of none, github, gitlab, token, or hmac_sha256.")
		return client.WebhookVerify{}, false
	}
}

func webhookVerifyFromAPI(v client.WebhookVerify, omitNone bool) *webhookVerifyModel {
	switch v.Kind {
	case "", "none":
		if omitNone {
			return nil
		}
		return &webhookVerifyModel{None: &webhookEmptyModel{}}
	case "github":
		return &webhookVerifyModel{Github: &webhookEmptyModel{}}
	case "gitlab":
		return &webhookVerifyModel{Gitlab: &webhookEmptyModel{}}
	case "token":
		return &webhookVerifyModel{Token: &webhookTokenVerifyModel{Header: stringVal(v.Header)}}
	case "hmac_sha256":
		return &webhookVerifyModel{HMACSHA256: &webhookHMACVerifyModel{
			Header: stringVal(v.Header),
			Prefix: stringVal(v.Prefix),
		}}
	default:
		return nil
	}
}

func webhookToModel(w *client.Webhook, project string, omitNoneVerify bool, secretVersion types.Int64) webhookResourceModel {
	return webhookResourceModel{
		ID:              types.Int64Value(w.ID),
		Project:         types.StringValue(project),
		Name:            types.StringValue(w.Name),
		SpecID:          types.Int64Value(w.Spec),
		Args:            stringVal(w.Args),
		When:            stringVal(w.When),
		BodyFormat:      types.StringValue(w.BodyFormat),
		Verify:          webhookVerifyFromAPI(w.Verify, omitNoneVerify),
		SecretWO:        types.StringNull(),
		SecretWOVersion: secretVersion,
		HookPath:        types.StringValue(fmt.Sprintf("/hooks/%s/%s", url.PathEscape(project), url.PathEscape(w.Name))),
		SecretSet:       types.BoolValue(w.Derived.SecretSet),
		SecretSetAt:     stringVal(w.SecretSetAt),
		Version:         types.Int64Value(w.Version),
		CreatedAt:       types.StringValue(w.CreatedAt),
		UpdatedAt:       types.StringValue(w.UpdatedAt),
	}
}
