package provider

import (
	"context"
	"encoding/json"
	"fmt"
	"strconv"
	"strings"

	"github.com/hashicorp/terraform-plugin-framework-jsontypes/jsontypes"
	"github.com/hashicorp/terraform-plugin-framework-validators/stringvalidator"
	"github.com/hashicorp/terraform-plugin-framework/attr"
	"github.com/hashicorp/terraform-plugin-framework/diag"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema"
	"github.com/hashicorp/terraform-plugin-framework/schema/validator"
	"github.com/hashicorp/terraform-plugin-framework/types"
	"github.com/metor-io/terraform-provider-mci/internal/client"
)

// configureProviderData extracts *ProviderData during Resource/DataSource Configure.
func configureProviderData(raw any, diags *diag.Diagnostics) *ProviderData {
	if raw == nil {
		return nil
	}
	data, ok := raw.(*ProviderData)
	if !ok {
		diags.AddError("Unexpected provider data type", fmt.Sprintf("Expected *ProviderData, got %T", raw))
		return nil
	}
	return data
}

func stringPtr(v types.String) *string {
	if v.IsNull() || v.IsUnknown() {
		return nil
	}
	s := v.ValueString()
	return &s
}

func stringVal(p *string) types.String {
	if p == nil {
		return types.StringNull()
	}
	return types.StringValue(*p)
}

func resolveProject(configured types.String, defaultProject string) string {
	if !configured.IsNull() && !configured.IsUnknown() && configured.ValueString() != "" {
		return configured.ValueString()
	}
	return defaultProject
}

// resolveProjectNameByID looks up a project's name given its numeric ID (used on import by ID).
func resolveProjectNameByID(ctx context.Context, c *client.Client, projectID *int64, fallback string) string {
	if projectID == nil {
		return fallback
	}
	if p, err := c.GetProject(ctx, strconv.FormatInt(*projectID, 10)); err == nil && p.Name != "" {
		return p.Name
	}
	return fallback
}

// parseScopedImport splits "<project>/<name>" or "<id>" for project-scoped resource imports.
func parseScopedImport(raw string) (id *int64, project string, name string, err error) {
	if n, pErr := strconv.ParseInt(raw, 10, 64); pErr == nil {
		return &n, "", "", nil
	}
	parts := strings.SplitN(raw, "/", 2)
	if len(parts) != 2 || parts[0] == "" || parts[1] == "" {
		return nil, "", "", fmt.Errorf("import ID must be `<project>/<name>` or a numeric `<id>`, got %q", raw)
	}
	return nil, parts[0], parts[1], nil
}

// metadataJSONFromAPI normalizes empty/null metadata to null so unset metadata doesn't drift.
func metadataJSONFromAPI(raw json.RawMessage) jsontypes.Normalized {
	trimmed := strings.TrimSpace(string(raw))
	if trimmed == "" || trimmed == "null" || trimmed == "{}" {
		return jsontypes.NewNormalizedNull()
	}
	return jsontypes.NewNormalizedValue(trimmed)
}

func metadataJSONToAPI(v jsontypes.Normalized) json.RawMessage {
	if v.IsNull() || v.IsUnknown() || strings.TrimSpace(v.ValueString()) == "" {
		return json.RawMessage("{}")
	}
	return json.RawMessage(v.ValueString())
}

// ---------- Shared Grant / Right schema and conversion ----------

type rightModel struct {
	Op       types.String `tfsdk:"op"`
	Resource types.String `tfsdk:"resource"`
	Name     types.String `tfsdk:"name"`
}

type grantModel struct {
	Role   types.String `tfsdk:"role"`
	Rights types.Set    `tfsdk:"rights"`
}

var rightAttrTypes = map[string]attr.Type{
	"op":       types.StringType,
	"resource": types.StringType,
	"name":     types.StringType,
}

var rightObjectType = types.ObjectType{AttrTypes: rightAttrTypes}

var grantAttrTypes = map[string]attr.Type{
	"role":   types.StringType,
	"rights": types.SetType{ElemType: rightObjectType},
}

func grantSchemaAttribute(required bool, description string) schema.SingleNestedAttribute {
	return schema.SingleNestedAttribute{
		Required:    required,
		Optional:    !required,
		Description: description,
		Attributes: map[string]schema.Attribute{
			"role": schema.StringAttribute{
				Optional:    true,
				Description: "Human role granted: `user` or `admin`.",
				Validators: []validator.String{
					stringvalidator.OneOf("user", "admin"),
				},
			},
			"rights": schema.SetNestedAttribute{
				Optional:    true,
				Description: "Fine-grained rights added on top of the role.",
				NestedObject: schema.NestedAttributeObject{
					Attributes: map[string]schema.Attribute{
						"op": schema.StringAttribute{
							Required:    true,
							Description: "Operation: create, read, update, delete, watch, logs_read, or run.",
							Validators: []validator.String{
								stringvalidator.OneOf("create", "read", "update", "delete", "watch", "logs_read", "run"),
							},
						},
						"resource": schema.StringAttribute{
							Required:    true,
							Description: "Resource kind: job, runner, queue, webhook, job_spec, or artifact.",
							Validators: []validator.String{
								stringvalidator.OneOf("job", "runner", "queue", "webhook", "job_spec", "artifact"),
							},
						},
						"name": schema.StringAttribute{
							Optional:    true,
							Description: "Optional name glob (* and ?) on named resources, or action label for (run, artifact).",
						},
					},
				},
			},
		},
	}
}

func grantToAPI(ctx context.Context, m *grantModel, diags *diag.Diagnostics) *client.Grant {
	if m == nil {
		return nil
	}
	g := &client.Grant{
		Role:   stringPtr(m.Role),
		Rights: []client.Right{},
	}
	if !m.Rights.IsNull() && !m.Rights.IsUnknown() {
		var items []rightModel
		diags.Append(m.Rights.ElementsAs(ctx, &items, false)...)
		if diags.HasError() {
			return nil
		}
		for _, it := range items {
			g.Rights = append(g.Rights, client.Right{
				Op:       it.Op.ValueString(),
				Resource: it.Resource.ValueString(),
				Name:     stringPtr(it.Name),
			})
		}
	}
	return g
}

func grantFromAPI(ctx context.Context, g *client.Grant, wantRightsEmptyAsNull bool, diags *diag.Diagnostics) *grantModel {
	if g == nil {
		return nil
	}
	var rightsSet types.Set
	if len(g.Rights) == 0 && wantRightsEmptyAsNull {
		rightsSet = types.SetNull(rightObjectType)
	} else {
		elems := make([]rightModel, 0, len(g.Rights))
		for _, r := range g.Rights {
			elems = append(elems, rightModel{
				Op:       types.StringValue(r.Op),
				Resource: types.StringValue(r.Resource),
				Name:     stringVal(r.Name),
			})
		}
		var d diag.Diagnostics
		rightsSet, d = types.SetValueFrom(ctx, rightObjectType, elems)
		diags.Append(d...)
	}
	return &grantModel{
		Role:   stringVal(g.Role),
		Rights: rightsSet,
	}
}
