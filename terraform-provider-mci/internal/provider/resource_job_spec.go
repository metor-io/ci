package provider

import (
	"context"
	"encoding/json"

	"github.com/hashicorp/terraform-plugin-framework-jsontypes/jsontypes"
	"github.com/hashicorp/terraform-plugin-framework/resource"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/int64planmodifier"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/planmodifier"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/stringplanmodifier"
	"github.com/hashicorp/terraform-plugin-framework/types"
	"github.com/metor-io/terraform-provider-mci/internal/client"
)

var (
	_ resource.Resource                = &jobSpecResource{}
	_ resource.ResourceWithConfigure   = &jobSpecResource{}
	_ resource.ResourceWithImportState = &jobSpecResource{}
)

type jobSpecResource struct {
	data *ProviderData
}

type jobSpecResourceModel struct {
	ID           types.Int64          `tfsdk:"id"`
	Project      types.String         `tfsdk:"project"`
	Name         types.String         `tfsdk:"name"`
	Description  types.String         `tfsdk:"description"`
	Program      types.String         `tfsdk:"program"`
	Revision     types.Int64          `tfsdk:"revision"`
	InputsJSON   jsontypes.Normalized `tfsdk:"inputs_json"`
	MetadataJSON jsontypes.Normalized `tfsdk:"metadata_json"`
	Version      types.Int64          `tfsdk:"version"`
	CreatedAt    types.String         `tfsdk:"created_at"`
	UpdatedAt    types.String         `tfsdk:"updated_at"`
}

func NewJobSpecResource() resource.Resource {
	return &jobSpecResource{}
}

func (r *jobSpecResource) Metadata(_ context.Context, req resource.MetadataRequest, resp *resource.MetadataResponse) {
	resp.TypeName = req.ProviderTypeName + "_job_spec"
}

func (r *jobSpecResource) Schema(_ context.Context, _ resource.SchemaRequest, resp *resource.SchemaResponse) {
	resp.Schema = schema.Schema{
		Description: "Manages a versioned Starlark JobSpec in a metor-ci project.",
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
				Description:   "Spec name, unique within its project. Cannot be renamed.",
				PlanModifiers: []planmodifier.String{stringplanmodifier.RequiresReplace()},
			},
			"description": schema.StringAttribute{
				Optional:    true,
				Description: "Free-form description shown in the GUI.",
			},
			"program": schema.StringAttribute{
				Required:    true,
				Description: "Starlark source defining `main(...)`.",
			},
			"revision": schema.Int64Attribute{
				Computed:    true,
				Description: "Server-maintained program revision, incremented when `program` changes.",
			},
			"inputs_json": schema.StringAttribute{
				Computed:    true,
				CustomType:  jsontypes.NormalizedType{},
				Description: "JSON array of inputs extracted by the server from `main(...)`.",
			},
			"metadata_json": schema.StringAttribute{
				Computed:    true,
				CustomType:  jsontypes.NormalizedType{},
				Description: "JSON object of the program's top-level `METADATA` dict.",
			},
			"version":    schema.Int64Attribute{Description: "The object's version on the server, which updates send as If-Match so a concurrent change is detected.", Computed: true},
			"created_at": schema.StringAttribute{Description: "When the object was created (RFC 3339).", Computed: true, PlanModifiers: []planmodifier.String{stringplanmodifier.UseStateForUnknown()}},
			"updated_at": schema.StringAttribute{Description: "When the object last changed (RFC 3339).", Computed: true},
		},
	}
}

func (r *jobSpecResource) Configure(_ context.Context, req resource.ConfigureRequest, resp *resource.ConfigureResponse) {
	r.data = configureProviderData(req.ProviderData, &resp.Diagnostics)
}

func (r *jobSpecResource) Create(ctx context.Context, req resource.CreateRequest, resp *resource.CreateResponse) {
	var plan jobSpecResourceModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &plan)...)
	if resp.Diagnostics.HasError() {
		return
	}

	proj := resolveProject(plan.Project, r.data.DefaultProject)
	created, err := r.data.Client.CreateJobSpec(ctx, proj, client.CreateJobSpec{
		Name:        plan.Name.ValueString(),
		Description: stringPtr(plan.Description),
		Program:     plan.Program.ValueString(),
	})
	if err != nil {
		resp.Diagnostics.AddError("Failed to create job spec", err.Error())
		return
	}

	state := jobSpecToModel(created, proj)
	resp.Diagnostics.Append(resp.State.Set(ctx, &state)...)
}

func (r *jobSpecResource) Read(ctx context.Context, req resource.ReadRequest, resp *resource.ReadResponse) {
	var state jobSpecResourceModel
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}

	spec, err := r.data.Client.GetJobSpec(ctx, state.ID.ValueInt64())
	if client.IsNotFound(err) {
		resp.State.RemoveResource(ctx)
		return
	}
	if err != nil {
		resp.Diagnostics.AddError("Failed to read job spec", err.Error())
		return
	}

	next := jobSpecToModel(spec, state.Project.ValueString())
	resp.Diagnostics.Append(resp.State.Set(ctx, &next)...)
}

func (r *jobSpecResource) Update(ctx context.Context, req resource.UpdateRequest, resp *resource.UpdateResponse) {
	var plan, state jobSpecResourceModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &plan)...)
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}

	updated, err := r.data.Client.UpdateJobSpec(
		ctx,
		state.ID.ValueInt64(),
		stringPtr(plan.Description),
		plan.Program.ValueString(),
	)
	if err != nil {
		resp.Diagnostics.AddError("Failed to update job spec", err.Error())
		return
	}

	next := jobSpecToModel(updated, state.Project.ValueString())
	resp.Diagnostics.Append(resp.State.Set(ctx, &next)...)
}

func (r *jobSpecResource) Delete(ctx context.Context, req resource.DeleteRequest, resp *resource.DeleteResponse) {
	var state jobSpecResourceModel
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}

	if err := r.data.Client.DeleteJobSpec(ctx, state.ID.ValueInt64()); err != nil && !client.IsNotFound(err) {
		resp.Diagnostics.AddError("Failed to delete job spec", err.Error())
	}
}

func (r *jobSpecResource) ImportState(ctx context.Context, req resource.ImportStateRequest, resp *resource.ImportStateResponse) {
	id, proj, name, err := parseScopedImport(req.ID)
	if err != nil {
		resp.Diagnostics.AddError("Invalid import ID", err.Error())
		return
	}
	var spec *client.JobSpec
	if id != nil {
		spec, err = r.data.Client.GetJobSpec(ctx, *id)
		if err == nil {
			proj = resolveProjectNameByID(ctx, r.data.Client, spec.Project, r.data.DefaultProject)
		}
	} else {
		spec, err = r.data.Client.GetJobSpecByName(ctx, proj, name)
	}
	if err != nil {
		resp.Diagnostics.AddError("Failed to import job spec", err.Error())
		return
	}

	state := jobSpecToModel(spec, proj)
	resp.Diagnostics.Append(resp.State.Set(ctx, &state)...)
}

func jobSpecToModel(s *client.JobSpec, project string) jobSpecResourceModel {
	inputsRaw := "[]"
	if len(s.Inputs) > 0 {
		if b, err := json.Marshal(s.Inputs); err == nil {
			inputsRaw = string(b)
		}
	}
	return jobSpecResourceModel{
		ID:           types.Int64Value(s.ID),
		Project:      types.StringValue(project),
		Name:         types.StringValue(s.Name),
		Description:  stringVal(s.Description),
		Program:      types.StringValue(s.Program),
		Revision:     types.Int64Value(int64(s.Revision)),
		InputsJSON:   jsontypes.NewNormalizedValue(inputsRaw),
		MetadataJSON: metadataJSONFromAPI(s.Metadata),
		Version:      types.Int64Value(s.Version),
		CreatedAt:    types.StringValue(s.CreatedAt),
		UpdatedAt:    types.StringValue(s.UpdatedAt),
	}
}
