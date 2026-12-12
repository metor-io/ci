package provider

import (
	"context"
	"strconv"

	"github.com/hashicorp/terraform-plugin-framework-jsontypes/jsontypes"
	"github.com/hashicorp/terraform-plugin-framework/diag"
	"github.com/hashicorp/terraform-plugin-framework/resource"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/int64planmodifier"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/planmodifier"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/stringplanmodifier"
	"github.com/hashicorp/terraform-plugin-framework/types"
	"github.com/metor-io/terraform-provider-mci/internal/client"
)

var (
	_ resource.Resource                = &projectResource{}
	_ resource.ResourceWithConfigure   = &projectResource{}
	_ resource.ResourceWithImportState = &projectResource{}
)

type projectResource struct {
	data *ProviderData
}

type projectResourceModel struct {
	ID           types.Int64          `tfsdk:"id"`
	Name         types.String         `tfsdk:"name"`
	Description  types.String         `tfsdk:"description"`
	MetadataJSON jsontypes.Normalized `tfsdk:"metadata_json"`
	IDTokenSub   types.List           `tfsdk:"id_token_sub"`
	Version      types.Int64          `tfsdk:"version"`
	CreatedAt    types.String         `tfsdk:"created_at"`
	UpdatedAt    types.String         `tfsdk:"updated_at"`
}

func NewProjectResource() resource.Resource {
	return &projectResource{}
}

func (r *projectResource) Metadata(_ context.Context, req resource.MetadataRequest, resp *resource.MetadataResponse) {
	resp.TypeName = req.ProviderTypeName + "_project"
}

func (r *projectResource) Schema(_ context.Context, _ resource.SchemaRequest, resp *resource.SchemaResponse) {
	resp.Schema = schema.Schema{
		Description: "Manages a metor-ci project.",
		Attributes: map[string]schema.Attribute{
			"id": schema.Int64Attribute{
				Computed: true,
				PlanModifiers: []planmodifier.Int64{
					int64planmodifier.UseStateForUnknown(),
				},
			},
			"name": schema.StringAttribute{
				Required:    true,
				Description: "Unique project name. Cannot be renamed after creation.",
				PlanModifiers: []planmodifier.String{
					stringplanmodifier.RequiresReplace(),
				},
			},
			"description": schema.StringAttribute{
				Optional:    true,
				Description: "Free-form description shown in the GUI.",
			},
			"metadata_json": schema.StringAttribute{
				Optional:    true,
				CustomType:  jsontypes.NormalizedType{},
				Description: "Project metadata as a JSON object (e.g. jsonencode({ \"git.repo\" = \"...\" })).",
			},
			"id_token_sub": schema.ListAttribute{
				Optional:    true,
				ElementType: types.StringType,
				Description: "Claim keys forming the project's OIDC ID token `sub` claim.",
			},
			"version":    schema.Int64Attribute{Description: "The object's version on the server, which updates send as If-Match so a concurrent change is detected.", Computed: true},
			"created_at": schema.StringAttribute{Description: "When the object was created (RFC 3339).", Computed: true, PlanModifiers: []planmodifier.String{stringplanmodifier.UseStateForUnknown()}},
			"updated_at": schema.StringAttribute{Description: "When the object last changed (RFC 3339).", Computed: true},
		},
	}
}

func (r *projectResource) Configure(_ context.Context, req resource.ConfigureRequest, resp *resource.ConfigureResponse) {
	r.data = configureProviderData(req.ProviderData, &resp.Diagnostics)
}

func (r *projectResource) Create(ctx context.Context, req resource.CreateRequest, resp *resource.CreateResponse) {
	var plan projectResourceModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &plan)...)
	if resp.Diagnostics.HasError() {
		return
	}

	var idTokenSub []string
	if !plan.IDTokenSub.IsNull() && !plan.IDTokenSub.IsUnknown() {
		resp.Diagnostics.Append(plan.IDTokenSub.ElementsAs(ctx, &idTokenSub, false)...)
		if resp.Diagnostics.HasError() {
			return
		}
	}

	created, err := r.data.Client.CreateProject(ctx, client.CreateProject{
		Name:        plan.Name.ValueString(),
		Description: stringPtr(plan.Description),
		Metadata:    metadataJSONToAPI(plan.MetadataJSON),
		IDTokenSub:  idTokenSub,
	})
	if err != nil {
		resp.Diagnostics.AddError("Failed to create project", err.Error())
		return
	}

	state := projectToModel(ctx, created, &resp.Diagnostics)
	if resp.Diagnostics.HasError() {
		return
	}
	resp.Diagnostics.Append(resp.State.Set(ctx, &state)...)
}

func (r *projectResource) Read(ctx context.Context, req resource.ReadRequest, resp *resource.ReadResponse) {
	var state projectResourceModel
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}

	proj, err := r.data.Client.GetProject(ctx, strconv.FormatInt(state.ID.ValueInt64(), 10))
	if client.IsNotFound(err) {
		resp.State.RemoveResource(ctx)
		return
	}
	if err != nil {
		resp.Diagnostics.AddError("Failed to read project", err.Error())
		return
	}

	next := projectToModel(ctx, proj, &resp.Diagnostics)
	if resp.Diagnostics.HasError() {
		return
	}
	resp.Diagnostics.Append(resp.State.Set(ctx, &next)...)
}

func (r *projectResource) Update(ctx context.Context, req resource.UpdateRequest, resp *resource.UpdateResponse) {
	var plan, state projectResourceModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &plan)...)
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}

	var idTokenSub []string
	if !plan.IDTokenSub.IsNull() && !plan.IDTokenSub.IsUnknown() {
		resp.Diagnostics.Append(plan.IDTokenSub.ElementsAs(ctx, &idTokenSub, false)...)
		if resp.Diagnostics.HasError() {
			return
		}
	}

	updated, err := r.data.Client.UpdateProject(
		ctx,
		state.ID.ValueInt64(),
		stringPtr(plan.Description),
		metadataJSONToAPI(plan.MetadataJSON),
		idTokenSub,
	)
	if err != nil {
		resp.Diagnostics.AddError("Failed to update project", err.Error())
		return
	}

	next := projectToModel(ctx, updated, &resp.Diagnostics)
	if resp.Diagnostics.HasError() {
		return
	}
	resp.Diagnostics.Append(resp.State.Set(ctx, &next)...)
}

func (r *projectResource) Delete(ctx context.Context, req resource.DeleteRequest, resp *resource.DeleteResponse) {
	var state projectResourceModel
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}

	if err := r.data.Client.DeleteProject(ctx, state.ID.ValueInt64()); err != nil && !client.IsNotFound(err) {
		resp.Diagnostics.AddError("Failed to delete project", err.Error())
	}
}

func (r *projectResource) ImportState(ctx context.Context, req resource.ImportStateRequest, resp *resource.ImportStateResponse) {
	proj, err := r.data.Client.GetProject(ctx, req.ID)
	if err != nil {
		resp.Diagnostics.AddError("Failed to import project", err.Error())
		return
	}
	state := projectToModel(ctx, proj, &resp.Diagnostics)
	if resp.Diagnostics.HasError() {
		return
	}
	resp.Diagnostics.Append(resp.State.Set(ctx, &state)...)
}

func projectToModel(ctx context.Context, p *client.Project, diags *diag.Diagnostics) projectResourceModel {
	subList := types.ListNull(types.StringType)
	if len(p.IDTokenSub) > 0 {
		var d diag.Diagnostics
		subList, d = types.ListValueFrom(ctx, types.StringType, p.IDTokenSub)
		diags.Append(d...)
	}
	return projectResourceModel{
		ID:           types.Int64Value(p.ID),
		Name:         types.StringValue(p.Name),
		Description:  stringVal(p.Description),
		MetadataJSON: metadataJSONFromAPI(p.Metadata),
		IDTokenSub:   subList,
		Version:      types.Int64Value(p.Version),
		CreatedAt:    types.StringValue(p.CreatedAt),
		UpdatedAt:    types.StringValue(p.UpdatedAt),
	}
}
