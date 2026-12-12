package provider

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"sync"
	"testing"

	"github.com/hashicorp/terraform-plugin-framework/providerserver"
	"github.com/hashicorp/terraform-plugin-go/tfprotov6"
	"github.com/hashicorp/terraform-plugin-go/tftypes"
)

func TestProviderSchemasValid(t *testing.T) {
	srv := providerserver.NewProtocol6(New("test")())()
	resp, err := srv.GetProviderSchema(context.Background(), &tfprotov6.GetProviderSchemaRequest{})
	if err != nil {
		t.Fatalf("GetProviderSchema error: %v", err)
	}
	for _, d := range resp.Diagnostics {
		t.Errorf("schema diagnostic: %s: %s", d.Summary, d.Detail)
	}

	wantResources := []string{
		"mci_project",
		"mci_queue",
		"mci_job_spec",
		"mci_webhook",
		"mci_identity_provider",
		"mci_role_binding",
	}
	for _, name := range wantResources {
		if _, ok := resp.ResourceSchemas[name]; !ok {
			t.Errorf("missing resource schema %q", name)
		}
	}

	wantDataSources := []string{
		"mci_server_info",
		"mci_oidc_config",
		"mci_project",
	}
	for _, name := range wantDataSources {
		if _, ok := resp.DataSourceSchemas[name]; !ok {
			t.Errorf("missing data source schema %q", name)
		}
	}
}

func TestWebhookWriteOnlySecretLifecycleProtocol6(t *testing.T) {
	var mu sync.Mutex
	var storedSecret string
	var secretSetAt *string
	version := int64(100)
	var bodyFormat = "json"
	var specID = int64(7)

	api := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		mu.Lock()
		defer mu.Unlock()

		writeHook := func(status int) {
			w.WriteHeader(status)
			_ = json.NewEncoder(w).Encode(map[string]any{
				"id":            15,
				"name":          "github",
				"project":       1,
				"version":       version,
				"created_at":    "2026-12-10T00:00:00Z",
				"updated_at":    "2026-12-10T00:00:00Z",
				"derived":       map[string]any{"secret_set": secretSetAt != nil},
				"spec":          specID,
				"verify":        map[string]any{"kind": "github"},
				"body_format":   bodyFormat,
				"secret_set_at": secretSetAt,
			})
		}

		switch {
		case r.Method == http.MethodGet && r.URL.Path == "/api/v1/info":
			writeInfo(w, APIVersion)
		case r.Method == http.MethodPost && r.URL.Path == "/api/v1/projects/default/webhooks":
			writeHook(http.StatusCreated)
		case r.Method == http.MethodPut && r.URL.Path == "/api/v1/webhooks/15/secret":
			var req struct{ Secret string }
			_ = json.NewDecoder(r.Body).Decode(&req)
			storedSecret = req.Secret
			ts := "2026-12-10T00:01:00Z"
			secretSetAt = &ts
			version++
			writeHook(http.StatusOK)
		case r.Method == http.MethodDelete && r.URL.Path == "/api/v1/webhooks/15/secret":
			storedSecret = ""
			secretSetAt = nil
			version++
			writeHook(http.StatusOK)
		case r.Method == http.MethodGet && r.URL.Path == "/api/v1/webhooks/15":
			writeHook(http.StatusOK)
		case r.Method == http.MethodPut && r.URL.Path == "/api/v1/webhooks/15":
			var req map[string]any
			_ = json.NewDecoder(r.Body).Decode(&req)
			if bf, ok := req["body_format"].(string); ok {
				bodyFormat = bf
			}
			version++
			writeHook(http.StatusOK)
		case r.Method == http.MethodDelete && r.URL.Path == "/api/v1/webhooks/15":
			w.WriteHeader(http.StatusNoContent)
		default:
			t.Errorf("unexpected %s %s", r.Method, r.URL.Path)
			w.WriteHeader(http.StatusNotFound)
		}
	}))
	defer api.Close()

	ctx := context.Background()
	srv := providerserver.NewProtocol6(New("test")())()
	schemaResp, err := srv.GetProviderSchema(ctx, &tfprotov6.GetProviderSchemaRequest{})
	if err != nil {
		t.Fatal(err)
	}

	// Configure provider
	provType := schemaResp.Provider.Block.ValueType()
	provVal := tftypes.NewValue(provType, map[string]tftypes.Value{
		"endpoint":        tftypes.NewValue(tftypes.String, api.URL),
		"token":           tftypes.NewValue(tftypes.String, "admin-tok"),
		"default_project": tftypes.NewValue(tftypes.String, nil),
		"ca_cert":         tftypes.NewValue(tftypes.String, nil),
		"ca_cert_pem":     tftypes.NewValue(tftypes.String, nil),
		"context":         tftypes.NewValue(tftypes.String, nil),
		"config_path":     tftypes.NewValue(tftypes.String, nil),
	})
	provDyn, err := tfprotov6.NewDynamicValue(provType, provVal)
	if err != nil {
		t.Fatal(err)
	}
	cfgResp, err := srv.ConfigureProvider(ctx, &tfprotov6.ConfigureProviderRequest{Config: &provDyn})
	if err != nil || len(cfgResp.Diagnostics) > 0 {
		t.Fatalf("ConfigureProvider failed: err=%v diags=%+v", err, cfgResp.Diagnostics)
	}

	// Plan & Create webhook with write-only secret
	hookSchema := schemaResp.ResourceSchemas["mci_webhook"].Block
	hookType := hookSchema.ValueType()
	verifyType := hookType.(tftypes.Object).AttributeTypes["verify"]
	verifyObj := verifyType.(tftypes.Object)
	emptyObjType := verifyObj.AttributeTypes["github"]

	buildConfig := func(secret *string, secretVer *int64, bf string) tftypes.Value {
		var secretVal tftypes.Value
		if secret != nil {
			secretVal = tftypes.NewValue(tftypes.String, *secret)
		} else {
			secretVal = tftypes.NewValue(tftypes.String, nil)
		}
		var verVal tftypes.Value
		if secretVer != nil {
			verVal = tftypes.NewValue(tftypes.Number, *secretVer)
		} else {
			verVal = tftypes.NewValue(tftypes.Number, nil)
		}
		return tftypes.NewValue(hookType, map[string]tftypes.Value{
			"id":          tftypes.NewValue(tftypes.Number, nil),
			"project":     tftypes.NewValue(tftypes.String, nil),
			"name":        tftypes.NewValue(tftypes.String, "github"),
			"spec_id":     tftypes.NewValue(tftypes.Number, int64(7)),
			"args":        tftypes.NewValue(tftypes.String, nil),
			"when":        tftypes.NewValue(tftypes.String, nil),
			"body_format": tftypes.NewValue(tftypes.String, bf),
			"verify": tftypes.NewValue(verifyType, map[string]tftypes.Value{
				"none":        tftypes.NewValue(verifyObj.AttributeTypes["none"], nil),
				"github":      tftypes.NewValue(emptyObjType, map[string]tftypes.Value{}),
				"gitlab":      tftypes.NewValue(verifyObj.AttributeTypes["gitlab"], nil),
				"token":       tftypes.NewValue(verifyObj.AttributeTypes["token"], nil),
				"hmac_sha256": tftypes.NewValue(verifyObj.AttributeTypes["hmac_sha256"], nil),
			}),
			"secret_wo":         secretVal,
			"secret_wo_version": verVal,
			"hook_path":         tftypes.NewValue(tftypes.String, nil),
			"secret_set":        tftypes.NewValue(tftypes.Bool, nil),
			"secret_set_at":     tftypes.NewValue(tftypes.String, nil),
			"version":           tftypes.NewValue(tftypes.Number, nil),
			"created_at":        tftypes.NewValue(tftypes.String, nil),
			"updated_at":        tftypes.NewValue(tftypes.String, nil),
		})
	}

	s1 := "super-secret-1"
	v1 := int64(1)
	cfg1 := buildConfig(&s1, &v1, "json")
	cfg1Dyn, err := tfprotov6.NewDynamicValue(hookType, cfg1)
	if err != nil {
		t.Fatal(err)
	}
	nullState, err := tfprotov6.NewDynamicValue(hookType, tftypes.NewValue(hookType, nil))
	if err != nil {
		t.Fatal(err)
	}

	planResp, err := srv.PlanResourceChange(ctx, &tfprotov6.PlanResourceChangeRequest{
		TypeName:         "mci_webhook",
		PriorState:       &nullState,
		ProposedNewState: &cfg1Dyn,
		Config:           &cfg1Dyn,
	})
	if err != nil || len(planResp.Diagnostics) > 0 {
		t.Fatalf("PlanResourceChange failed: err=%v diags=%+v", err, planResp.Diagnostics)
	}

	applyResp, err := srv.ApplyResourceChange(ctx, &tfprotov6.ApplyResourceChangeRequest{
		TypeName:     "mci_webhook",
		PriorState:   &nullState,
		PlannedState: planResp.PlannedState,
		Config:       &cfg1Dyn,
	})
	if err != nil || len(applyResp.Diagnostics) > 0 {
		t.Fatalf("ApplyResourceChange create failed: err=%v diags=%+v", err, applyResp.Diagnostics)
	}

	if storedSecret != "super-secret-1" {
		t.Fatalf("expected server to receive secret, got %q", storedSecret)
	}

	// Verify secret_wo is null in resulting state and secret_set is true
	stateVal, err := applyResp.NewState.Unmarshal(hookType)
	if err != nil {
		t.Fatal(err)
	}
	var attrs map[string]tftypes.Value
	if err := stateVal.As(&attrs); err != nil {
		t.Fatal(err)
	}
	if !attrs["secret_wo"].IsNull() {
		t.Fatalf("secret_wo leaked into state: %v", attrs["secret_wo"])
	}
	var secretSet bool
	_ = attrs["secret_set"].As(&secretSet)
	if !secretSet {
		t.Fatalf("expected secret_set=true")
	}

	// Destroy
	delResp, err := srv.ApplyResourceChange(ctx, &tfprotov6.ApplyResourceChangeRequest{
		TypeName:     "mci_webhook",
		PriorState:   applyResp.NewState,
		PlannedState: &nullState,
		Config:       &nullState,
	})
	if err != nil || len(delResp.Diagnostics) > 0 {
		t.Fatalf("ApplyResourceChange destroy failed: err=%v diags=%+v", err, delResp.Diagnostics)
	}
}

// writeInfo answers GET /api/v1/info for a server speaking apiVersion.
func writeInfo(w http.ResponseWriter, apiVersion int) {
	_ = json.NewEncoder(w).Encode(map[string]any{
		"api_version":             apiVersion,
		"server_version":          "0.1.0",
		"runner_stale_after_secs": 300,
		"event_retention_hours":   72,
		"now":                     "2026-12-10T00:00:00Z",
		"caller":                  map[string]any{"role": "admin"},
	})
}

func TestConfigureRejectsOtherAPIVersions(t *testing.T) {
	api := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/api/v1/info" {
			t.Errorf("unexpected %s %s", r.Method, r.URL.Path)
			w.WriteHeader(http.StatusNotFound)
			return
		}
		writeInfo(w, APIVersion+1)
	}))
	defer api.Close()

	ctx := context.Background()
	srv := providerserver.NewProtocol6(New("test")())()
	schemaResp, err := srv.GetProviderSchema(ctx, &tfprotov6.GetProviderSchemaRequest{})
	if err != nil {
		t.Fatal(err)
	}
	provType := schemaResp.Provider.Block.ValueType()
	provDyn, err := tfprotov6.NewDynamicValue(provType, tftypes.NewValue(provType, map[string]tftypes.Value{
		"endpoint":        tftypes.NewValue(tftypes.String, api.URL),
		"token":           tftypes.NewValue(tftypes.String, "admin-tok"),
		"default_project": tftypes.NewValue(tftypes.String, nil),
		"ca_cert":         tftypes.NewValue(tftypes.String, nil),
		"ca_cert_pem":     tftypes.NewValue(tftypes.String, nil),
		"context":         tftypes.NewValue(tftypes.String, nil),
		"config_path":     tftypes.NewValue(tftypes.String, nil),
	}))
	if err != nil {
		t.Fatal(err)
	}
	resp, err := srv.ConfigureProvider(ctx, &tfprotov6.ConfigureProviderRequest{Config: &provDyn})
	if err != nil {
		t.Fatal(err)
	}
	if len(resp.Diagnostics) != 1 || resp.Diagnostics[0].Summary != "Unsupported metor-ci API version" {
		t.Fatalf("expected one API version diagnostic, got %+v", resp.Diagnostics)
	}
}

// With neither endpoint nor token set, the provider takes both from the metor-ci CLI's current
// context, as `metor-ci auth login` leaves it.
func TestConfigureFromCLIContext(t *testing.T) {
	for _, k := range []string{"METOR_CI_API_URL", "METOR_CI_TOKEN", "METOR_CI_CONTEXT", "METOR_CI_PROJECT", "METOR_CI_CA_CERT", "METOR_CI_CONFIG"} {
		t.Setenv(k, "")
	}
	var auth string
	api := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		auth = r.Header.Get("Authorization")
		writeInfo(w, APIVersion)
	}))
	defer api.Close()

	cfgPath := filepath.Join(t.TempDir(), "config.toml")
	text := fmt.Sprintf("[cli]\ncontext = \"test\"\n\n[cli.contexts.test]\napi_url = %q\ntoken = \"cli-tok\"\n", api.URL)
	if err := os.WriteFile(cfgPath, []byte(text), 0o600); err != nil {
		t.Fatal(err)
	}

	ctx := context.Background()
	srv := providerserver.NewProtocol6(New("test")())()
	schemaResp, err := srv.GetProviderSchema(ctx, &tfprotov6.GetProviderSchemaRequest{})
	if err != nil {
		t.Fatal(err)
	}
	provType := schemaResp.Provider.Block.ValueType()
	provDyn, err := tfprotov6.NewDynamicValue(provType, tftypes.NewValue(provType, map[string]tftypes.Value{
		"endpoint":        tftypes.NewValue(tftypes.String, nil),
		"token":           tftypes.NewValue(tftypes.String, nil),
		"default_project": tftypes.NewValue(tftypes.String, nil),
		"ca_cert":         tftypes.NewValue(tftypes.String, nil),
		"ca_cert_pem":     tftypes.NewValue(tftypes.String, nil),
		"context":         tftypes.NewValue(tftypes.String, nil),
		"config_path":     tftypes.NewValue(tftypes.String, cfgPath),
	}))
	if err != nil {
		t.Fatal(err)
	}
	resp, err := srv.ConfigureProvider(ctx, &tfprotov6.ConfigureProviderRequest{Config: &provDyn})
	if err != nil {
		t.Fatal(err)
	}
	if len(resp.Diagnostics) != 0 {
		t.Fatalf("unexpected diagnostics: %+v", resp.Diagnostics)
	}
	if auth != "Bearer cli-tok" {
		t.Fatalf("Authorization = %q, want the context's token", auth)
	}
}
