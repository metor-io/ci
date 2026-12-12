package provider

import (
	"context"

	"github.com/hashicorp/terraform-plugin-framework-validators/int64validator"
	"github.com/hashicorp/terraform-plugin-framework/resource"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/booldefault"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/int64default"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/int64planmodifier"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/planmodifier"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/stringplanmodifier"
	"github.com/hashicorp/terraform-plugin-framework/schema/validator"
	"github.com/hashicorp/terraform-plugin-framework/types"
	"github.com/metor-io/terraform-provider-mci/internal/client"
)

var (
	_ resource.Resource                = &queueResource{}
	_ resource.ResourceWithConfigure   = &queueResource{}
	_ resource.ResourceWithImportState = &queueResource{}
)

type queueResource struct {
	data *ProviderData
}

type queueResourceModel struct {
	ID          types.Int64  `tfsdk:"id"`
	Project     types.String `tfsdk:"project"`
	Name        types.String `tfsdk:"name"`
	Concurrency types.Int64  `tfsdk:"concurrency"`
	Paused      types.Bool   `tfsdk:"paused"`
	Version     types.Int64  `tfsdk:"version"`
	CreatedAt   types.String `tfsdk:"created_at"`
	UpdatedAt   types.String `tfsdk:"updated_at"`
}

func NewQueueResource() resource.Resource {
	return &queueResource{}
}

func (r *queueResource) Metadata(_ context.Context, req resource.MetadataRequest, resp *resource.MetadataResponse) {
	resp.TypeName = req.ProviderTypeName + "_queue"
}

func (r *queueResource) Schema(_ context.Context, _ resource.SchemaRequest, resp *resource.SchemaResponse) {
	resp.Schema = schema.Schema{
		Description: "Manages a metor-ci queue within a project.",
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
				Description:   "Queue name, unique within its project. Cannot be renamed.",
				PlanModifiers: []planmodifier.String{stringplanmodifier.RequiresReplace()},
			},
			"concurrency": schema.Int64Attribute{
				Optional:    true,
				Computed:    true,
				Default:     int64default.StaticInt64(1),
				Description: "Maximum active jobs admitted concurrently (1..1024).",
				Validators:  []validator.Int64{int64validator.Between(1, 1024)},
			},
			"paused": schema.BoolAttribute{
				Optional:    true,
				Computed:    true,
				Default:     booldefault.StaticBool(false),
				Description: "When true, waiting entries are not popped into active jobs.",
			},
			"version":    schema.Int64Attribute{Description: "The object's version on the server, which updates send as If-Match so a concurrent change is detected.", Computed: true},
			"created_at": schema.StringAttribute{Description: "When the object was created (RFC 3339).", Computed: true, PlanModifiers: []planmodifier.String{stringplanmodifier.UseStateForUnknown()}},
			"updated_at": schema.StringAttribute{Description: "When the object last changed (RFC 3339).", Computed: true},
		},
	}
}

func (r *queueResource) Configure(_ context.Context, req resource.ConfigureRequest, resp *resource.ConfigureResponse) {
	r.data = configureProviderData(req.ProviderData, &resp.Diagnostics)
}

func (r *queueResource) Create(ctx context.Context, req resource.CreateRequest, resp *resource.CreateResponse) {
	var plan queueResourceModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &plan)...)
	if resp.Diagnostics.HasError() {
		return
	}

	proj := resolveProject(plan.Project, r.data.DefaultProject)
	created, err := r.data.Client.CreateQueue(ctx, proj, client.CreateQueue{
		Name:        plan.Name.ValueString(),
		Concurrency: uint32(plan.Concurrency.ValueInt64()),
		Paused:      plan.Paused.ValueBool(),
	})
	if err != nil {
		resp.Diagnostics.AddError("Failed to create queue", err.Error())
		return
	}

	state := queueToModel(created, proj)
	resp.Diagnostics.Append(resp.State.Set(ctx, &state)...)
}

func (r *queueResource) Read(ctx context.Context, req resource.ReadRequest, resp *resource.ReadResponse) {
	var state queueResourceModel
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}

	q, err := r.data.Client.GetQueue(ctx, state.ID.ValueInt64())
	if client.IsNotFound(err) {
		resp.State.RemoveResource(ctx)
		return
	}
	if err != nil {
		resp.Diagnostics.AddError("Failed to read queue", err.Error())
		return
	}

	next := queueToModel(q, state.Project.ValueString())
	resp.Diagnostics.Append(resp.State.Set(ctx, &next)...)
}

func (r *queueResource) Update(ctx context.Context, req resource.UpdateRequest, resp *resource.UpdateResponse) {
	var plan, state queueResourceModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &plan)...)
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}

	updated, err := r.data.Client.UpdateQueue(
		ctx,
		state.ID.ValueInt64(),
		uint32(plan.Concurrency.ValueInt64()),
		plan.Paused.ValueBool(),
	)
	if err != nil {
		resp.Diagnostics.AddError("Failed to update queue", err.Error())
		return
	}

	next := queueToModel(updated, state.Project.ValueString())
	resp.Diagnostics.Append(resp.State.Set(ctx, &next)...)
}

func (r *queueResource) Delete(ctx context.Context, req resource.DeleteRequest, resp *resource.DeleteResponse) {
	var state queueResourceModel
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}

	if err := r.data.Client.DeleteQueue(ctx, state.ID.ValueInt64()); err != nil && !client.IsNotFound(err) {
		resp.Diagnostics.AddError("Failed to delete queue", err.Error())
	}
}

func (r *queueResource) ImportState(ctx context.Context, req resource.ImportStateRequest, resp *resource.ImportStateResponse) {
	id, proj, name, err := parseScopedImport(req.ID)
	if err != nil {
		resp.Diagnostics.AddError("Invalid import ID", err.Error())
		return
	}
	var q *client.Queue
	if id != nil {
		q, err = r.data.Client.GetQueue(ctx, *id)
		if err == nil {
			proj = resolveProjectNameByID(ctx, r.data.Client, q.Project, r.data.DefaultProject)
		}
	} else {
		q, err = r.data.Client.GetQueueByName(ctx, proj, name)
	}
	if err != nil {
		resp.Diagnostics.AddError("Failed to import queue", err.Error())
		return
	}

	state := queueToModel(q, proj)
	resp.Diagnostics.Append(resp.State.Set(ctx, &state)...)
}

func queueToModel(q *client.Queue, project string) queueResourceModel {
	return queueResourceModel{
		ID:          types.Int64Value(q.ID),
		Project:     types.StringValue(project),
		Name:        types.StringValue(q.Name),
		Concurrency: types.Int64Value(int64(q.Concurrency)),
		Paused:      types.BoolValue(q.Paused),
		Version:     types.Int64Value(q.Version),
		CreatedAt:   types.StringValue(q.CreatedAt),
		UpdatedAt:   types.StringValue(q.UpdatedAt),
	}
}
