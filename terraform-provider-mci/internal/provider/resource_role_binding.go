package provider

import (
	"context"
	"strconv"

	"github.com/hashicorp/terraform-plugin-framework-validators/objectvalidator"
	"github.com/hashicorp/terraform-plugin-framework-validators/stringvalidator"
	"github.com/hashicorp/terraform-plugin-framework/diag"
	"github.com/hashicorp/terraform-plugin-framework/path"
	"github.com/hashicorp/terraform-plugin-framework/resource"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/int64planmodifier"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/planmodifier"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/stringplanmodifier"
	"github.com/hashicorp/terraform-plugin-framework/schema/validator"
	"github.com/hashicorp/terraform-plugin-framework/types"
	"github.com/metor-io/terraform-provider-mci/internal/client"
)

var (
	_ resource.Resource                = &roleBindingResource{}
	_ resource.ResourceWithConfigure   = &roleBindingResource{}
	_ resource.ResourceWithImportState = &roleBindingResource{}
)

type roleBindingResource struct {
	data *ProviderData
}

type subjectUserModel struct {
	ID    types.String `tfsdk:"id"`
	Login types.String `tfsdk:"login"`
}

type subjectEmailModel struct {
	Email types.String `tfsdk:"email"`
}

type subjectGroupModel struct {
	ID types.String `tfsdk:"id"`
}

type subjectModel struct {
	User  *subjectUserModel  `tfsdk:"user"`
	Email *subjectEmailModel `tfsdk:"email"`
	Group *subjectGroupModel `tfsdk:"group"`
}

type roleBindingResourceModel struct {
	ID          types.Int64   `tfsdk:"id"`
	Name        types.String  `tfsdk:"name"`
	ProviderID  types.Int64   `tfsdk:"provider_id"`
	Subject     *subjectModel `tfsdk:"subject"`
	When        types.String  `tfsdk:"when"`
	Grant       *grantModel   `tfsdk:"grant"`
	Description types.String  `tfsdk:"description"`
	Version     types.Int64   `tfsdk:"version"`
	CreatedAt   types.String  `tfsdk:"created_at"`
	UpdatedAt   types.String  `tfsdk:"updated_at"`
}

func NewRoleBindingResource() resource.Resource {
	return &roleBindingResource{}
}

func (r *roleBindingResource) Metadata(_ context.Context, req resource.MetadataRequest, resp *resource.MetadataResponse) {
	resp.TypeName = req.ProviderTypeName + "_role_binding"
}

func (r *roleBindingResource) Schema(_ context.Context, _ resource.SchemaRequest, resp *resource.SchemaResponse) {
	resp.Schema = schema.Schema{
		Description: "Grants a role and/or rights to a user, email, or group from an identity provider.",
		Attributes: map[string]schema.Attribute{
			"id": schema.Int64Attribute{
				Computed:      true,
				PlanModifiers: []planmodifier.Int64{int64planmodifier.UseStateForUnknown()},
			},
			"name": schema.StringAttribute{
				Required:      true,
				Description:   "Unique role binding name. Cannot be renamed.",
				PlanModifiers: []planmodifier.String{stringplanmodifier.RequiresReplace()},
			},
			"provider_id": schema.Int64Attribute{
				Required:      true,
				Description:   "Numeric ID of the identity provider. Immutable on the server.",
				PlanModifiers: []planmodifier.Int64{int64planmodifier.RequiresReplace()},
			},
			"subject": schema.SingleNestedAttribute{
				Required:    true,
				Description: "Who this binding applies to: exactly one of `user`, `email`, or `group`.",
				Attributes: map[string]schema.Attribute{
					"user": schema.SingleNestedAttribute{
						Optional: true,
						Validators: []validator.Object{
							objectvalidator.ExactlyOneOf(
								path.MatchRelative().AtParent().AtName("email"),
								path.MatchRelative().AtParent().AtName("group"),
							),
						},
						Attributes: map[string]schema.Attribute{
							"id": schema.StringAttribute{
								Optional:    true,
								Computed:    true,
								Description: "Provider's stable user ID (OIDC `sub`, Entra `oid`, GitHub numeric ID). Optional when `login` is set for GitHub.",
								Validators: []validator.String{
									stringvalidator.AtLeastOneOf(path.MatchRelative().AtParent().AtName("login")),
								},
							},
							"login": schema.StringAttribute{
								Optional:    true,
								Description: "GitHub username; resolved to the stable numeric `id` on save.",
							},
						},
					},
					"email": schema.SingleNestedAttribute{
						Optional: true,
						Attributes: map[string]schema.Attribute{
							"email": schema.StringAttribute{Required: true, Description: "Email address the provider verified for the user."},
						},
					},
					"group": schema.SingleNestedAttribute{
						Optional: true,
						Attributes: map[string]schema.Attribute{
							"id": schema.StringAttribute{Required: true, Description: "Group as the provider names it: an OIDC group claim value, an Entra group object ID, or a GitHub `org` or `org/team` slug."},
						},
					},
				},
			},
			"when": schema.StringAttribute{
				Optional:    true,
				Description: "Optional Starlark predicate over the normalized identity.",
			},
			"grant":       grantSchemaAttribute(true, "Role and/or rights granted when this binding matches."),
			"description": schema.StringAttribute{Optional: true, Description: "Free-form note on why the binding exists."},
			"version":     schema.Int64Attribute{Description: "The object's version on the server, which updates send as If-Match so a concurrent change is detected.", Computed: true},
			"created_at":  schema.StringAttribute{Description: "When the object was created (RFC 3339).", Computed: true, PlanModifiers: []planmodifier.String{stringplanmodifier.UseStateForUnknown()}},
			"updated_at":  schema.StringAttribute{Description: "When the object last changed (RFC 3339).", Computed: true},
		},
	}
}

func (r *roleBindingResource) Configure(_ context.Context, req resource.ConfigureRequest, resp *resource.ConfigureResponse) {
	r.data = configureProviderData(req.ProviderData, &resp.Diagnostics)
}

func (r *roleBindingResource) Create(ctx context.Context, req resource.CreateRequest, resp *resource.CreateResponse) {
	var plan roleBindingResourceModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &plan)...)
	if resp.Diagnostics.HasError() {
		return
	}

	subj, ok := subjectToAPI(plan.Subject, &resp.Diagnostics)
	if !ok {
		return
	}
	grant := grantToAPI(ctx, plan.Grant, &resp.Diagnostics)
	if resp.Diagnostics.HasError() || grant == nil {
		return
	}

	created, err := r.data.Client.CreateRoleBinding(ctx, client.CreateRoleBinding{
		Name:        plan.Name.ValueString(),
		Provider:    plan.ProviderID.ValueInt64(),
		Subject:     subj,
		When:        stringPtr(plan.When),
		Grant:       *grant,
		Description: stringPtr(plan.Description),
	})
	if err != nil {
		resp.Diagnostics.AddError("Failed to create role binding", err.Error())
		return
	}

	state := roleBindingToModel(ctx, created, plan.Grant.Rights.IsNull(), &resp.Diagnostics)
	if resp.Diagnostics.HasError() {
		return
	}
	resp.Diagnostics.Append(resp.State.Set(ctx, &state)...)
}

func (r *roleBindingResource) Read(ctx context.Context, req resource.ReadRequest, resp *resource.ReadResponse) {
	var state roleBindingResourceModel
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}

	b, err := r.data.Client.GetRoleBinding(ctx, strconv.FormatInt(state.ID.ValueInt64(), 10))
	if client.IsNotFound(err) {
		resp.State.RemoveResource(ctx)
		return
	}
	if err != nil {
		resp.Diagnostics.AddError("Failed to read role binding", err.Error())
		return
	}

	wantRightsNull := state.Grant == nil || state.Grant.Rights.IsNull()
	next := roleBindingToModel(ctx, b, wantRightsNull, &resp.Diagnostics)
	if resp.Diagnostics.HasError() {
		return
	}
	resp.Diagnostics.Append(resp.State.Set(ctx, &next)...)
}

func (r *roleBindingResource) Update(ctx context.Context, req resource.UpdateRequest, resp *resource.UpdateResponse) {
	var plan, state roleBindingResourceModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &plan)...)
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}

	subj, ok := subjectToAPI(plan.Subject, &resp.Diagnostics)
	if !ok {
		return
	}
	grant := grantToAPI(ctx, plan.Grant, &resp.Diagnostics)
	if resp.Diagnostics.HasError() || grant == nil {
		return
	}

	updated, err := r.data.Client.UpdateRoleBinding(ctx, state.ID.ValueInt64(), client.PutRoleBinding{
		Subject:     subj,
		When:        stringPtr(plan.When),
		Grant:       *grant,
		Description: stringPtr(plan.Description),
	})
	if err != nil {
		resp.Diagnostics.AddError("Failed to update role binding", err.Error())
		return
	}

	next := roleBindingToModel(ctx, updated, plan.Grant.Rights.IsNull(), &resp.Diagnostics)
	if resp.Diagnostics.HasError() {
		return
	}
	resp.Diagnostics.Append(resp.State.Set(ctx, &next)...)
}

func (r *roleBindingResource) Delete(ctx context.Context, req resource.DeleteRequest, resp *resource.DeleteResponse) {
	var state roleBindingResourceModel
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}

	if err := r.data.Client.DeleteRoleBinding(ctx, state.ID.ValueInt64()); err != nil && !client.IsNotFound(err) {
		resp.Diagnostics.AddError("Failed to delete role binding", err.Error())
	}
}

func (r *roleBindingResource) ImportState(ctx context.Context, req resource.ImportStateRequest, resp *resource.ImportStateResponse) {
	b, err := r.data.Client.GetRoleBinding(ctx, req.ID)
	if err != nil {
		resp.Diagnostics.AddError("Failed to import role binding", err.Error())
		return
	}
	state := roleBindingToModel(ctx, b, len(b.Grant.Rights) == 0, &resp.Diagnostics)
	if resp.Diagnostics.HasError() {
		return
	}
	resp.Diagnostics.Append(resp.State.Set(ctx, &state)...)
}

func subjectToAPI(s *subjectModel, diags *diag.Diagnostics) (client.Subject, bool) {
	if s == nil {
		diags.AddAttributeError(path.Root("subject"), "Missing subject", "Specify one of user, email, or group.")
		return client.Subject{}, false
	}
	switch {
	case s.User != nil:
		id := ""
		if !s.User.ID.IsNull() && !s.User.ID.IsUnknown() {
			id = s.User.ID.ValueString()
		}
		return client.Subject{Kind: "user", ID: id, Login: stringPtr(s.User.Login)}, true
	case s.Email != nil:
		return client.Subject{Kind: "email", Email: s.Email.Email.ValueString()}, true
	case s.Group != nil:
		return client.Subject{Kind: "group", ID: s.Group.ID.ValueString()}, true
	default:
		diags.AddAttributeError(path.Root("subject"), "Invalid subject", "Specify one of user, email, or group.")
		return client.Subject{}, false
	}
}

func subjectFromAPI(s client.Subject) *subjectModel {
	switch s.Kind {
	case "user":
		return &subjectModel{User: &subjectUserModel{
			ID:    types.StringValue(s.ID),
			Login: stringVal(s.Login),
		}}
	case "email":
		return &subjectModel{Email: &subjectEmailModel{
			Email: types.StringValue(s.Email),
		}}
	case "group":
		return &subjectModel{Group: &subjectGroupModel{
			ID: types.StringValue(s.ID),
		}}
	default:
		return nil
	}
}

func roleBindingToModel(ctx context.Context, b *client.RoleBinding, wantRightsNull bool, diags *diag.Diagnostics) roleBindingResourceModel {
	g := b.Grant
	return roleBindingResourceModel{
		ID:          types.Int64Value(b.ID),
		Name:        types.StringValue(b.Name),
		ProviderID:  types.Int64Value(b.Provider),
		Subject:     subjectFromAPI(b.Subject),
		When:        stringVal(b.When),
		Grant:       grantFromAPI(ctx, &g, wantRightsNull, diags),
		Description: stringVal(b.Description),
		Version:     types.Int64Value(b.Version),
		CreatedAt:   types.StringValue(b.CreatedAt),
		UpdatedAt:   types.StringValue(b.UpdatedAt),
	}
}
