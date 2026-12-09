package main

import (
	"crypto/ed25519"
	"crypto/sha256"
	"encoding/json"
	"encoding/pem"
	"fmt"
	"reflect"
	"slices"
	"sort"
	"strconv"
	"strings"
	"sync"
	"testing"

	"github.com/pulumi/pulumi/sdk/v3/go/common/resource"
	"github.com/pulumi/pulumi/sdk/v3/go/pulumi"
	pulumirpc "github.com/pulumi/pulumi/sdk/v3/proto/go"
	"golang.org/x/crypto/ssh"
)

const (
	testProject  = "kamori-hosted"
	testStack    = "production"
	testStackURN = "urn:pulumi:" + testStack + "::" + testProject + "::pulumi:pulumi:Stack::" + testProject + "-" + testStack
)

// registration is one RegisterResource call seen by the mock monitor.
type registration struct {
	typeToken string
	name      string
	inputs    resource.PropertyMap
	rpc       *pulumirpc.RegisterResourceRequest
}

func (r registration) key() string { return r.typeToken + "::" + r.name }

func (r registration) protected() bool {
	return r.rpc.Protect != nil && *r.rpc.Protect
}

func (r registration) retained() bool {
	return r.rpc.RetainOnDelete != nil && *r.rpc.RetainOnDelete
}

func (r registration) boolInput(t *testing.T, name string) bool {
	t.Helper()
	value, ok := r.inputs[resource.PropertyKey(name)]
	if !ok || !value.IsBool() {
		t.Fatalf("%s has no boolean input %q (inputs %v)", r.key(), name, r.inputs)
	}
	return value.BoolValue()
}

type testKeyMaterial struct{ private, public string }

var (
	testSSHKeysMu sync.Mutex
	testSSHKeys   = map[string]testKeyMaterial{}
)

// testSSHKey returns the same key for a name in every run of the program, so
// runs in different modes can be compared input by input. The OpenSSH
// encoding contains random check bytes, hence the cache.
func testSSHKey(name string) (testKeyMaterial, error) {
	testSSHKeysMu.Lock()
	defer testSSHKeysMu.Unlock()
	if material, ok := testSSHKeys[name]; ok {
		return material, nil
	}
	seed := sha256.Sum256([]byte("kamori-infra-test:" + name))
	private := ed25519.NewKeyFromSeed(seed[:])
	block, err := ssh.MarshalPrivateKey(private, name)
	if err != nil {
		return testKeyMaterial{}, err
	}
	public, err := ssh.NewPublicKey(private.Public())
	if err != nil {
		return testKeyMaterial{}, err
	}
	material := testKeyMaterial{
		private: string(pem.EncodeToMemory(block)),
		public:  string(ssh.MarshalAuthorizedKey(public)),
	}
	testSSHKeys[name] = material
	return material, nil
}

type recordingMocks struct {
	mu            sync.Mutex
	nextID        int
	registrations map[string]registration
	duplicates    []string
}

func (m *recordingMocks) NewResource(args pulumi.MockResourceArgs) (string, resource.PropertyMap, error) {
	m.mu.Lock()
	defer m.mu.Unlock()
	entry := registration{typeToken: args.TypeToken, name: args.Name, inputs: args.Inputs, rpc: args.RegisterRPC}
	if _, seen := m.registrations[entry.key()]; seen {
		m.duplicates = append(m.duplicates, entry.key())
	}
	m.registrations[entry.key()] = entry

	m.nextID++
	outputs := args.Inputs.Copy()
	switch args.TypeToken {
	case "tls:index/privateKey:PrivateKey":
		// security.go parses the SSH CA private key and the host public keys,
		// so the mock returns real, deterministic OpenSSH material.
		material, err := testSSHKey(args.Name)
		if err != nil {
			return "", nil, err
		}
		outputs["privateKeyOpenssh"] = resource.NewProperty(material.private)
		outputs["privateKeyPem"] = resource.NewProperty(material.private)
		outputs["publicKeyOpenssh"] = resource.NewProperty(material.public)
	case "hcloud:index/zone:Zone":
		outputs["authoritativeNameservers"] = resource.NewProperty(resource.PropertyMap{
			"assigneds": resource.NewProperty([]resource.PropertyValue{
				resource.NewProperty("ns1.test.invalid."),
				resource.NewProperty("ns2.test.invalid."),
				resource.NewProperty("ns3.test.invalid."),
			}),
		})
	}
	// hcloud IDs are numeric; idToInt rejects anything else.
	return strconv.Itoa(1000 + m.nextID), outputs, nil
}

func (m *recordingMocks) Call(args pulumi.MockCallArgs) (resource.PropertyMap, error) {
	return nil, fmt.Errorf("unexpected invoke %s", args.Token)
}

// fullTestConfig holds a dummy value for every key the paused program reads.
func fullTestConfig(mode string) map[string]string {
	config := map[string]string{
		"kamori:deploymentMode":        mode,
		"kamori:hostProvisioningPhase": "retire",
		"kamori:databaseVolumeSizeGB":  "100",
		"kamori:sshKeys":               "operator-key-main",
	}
	for _, key := range []string{
		"hcloudToken", "porkbunApiKey", "porkbunSecretApiKey",
		"hetznerObjectAccessKey", "hetznerObjectSecretKey",
		"databasePassword", "valkeyPassword", "jwtSecret", "adminTotpKek", "authTotpKek",
		"b2RuntimeKeyId", "b2RuntimeApplicationKey", "metricsBearerToken",
		"opaqueServerSetup", "refreshRotationKey",
		"postgresBackupKeyId", "postgresBackupApplicationKey",
		"b2ReplicationKeyId", "b2ReplicationApplicationKey",
	} {
		config["kamori:"+key] = "test-" + key
	}
	return config
}

func runProgramWithMocks(t *testing.T, config map[string]string) map[string]registration {
	t.Helper()
	encoded, err := json.Marshal(config)
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("PULUMI_CONFIG", string(encoded))
	mocks := &recordingMocks{registrations: map[string]registration{}}
	body := func(ctx *pulumi.Context) (err error) {
		// A missing required config value panics; report it as a failure.
		defer func() {
			if recovered := recover(); recovered != nil {
				err = fmt.Errorf("program panicked: %v", recovered)
			}
		}()
		return program(ctx)
	}
	if err := pulumi.RunErr(body, pulumi.WithMocks(testProject, testStack, mocks)); err != nil {
		t.Fatalf("program failed: %v", err)
	}
	if len(mocks.duplicates) > 0 {
		t.Fatalf("resources registered twice: %v", mocks.duplicates)
	}
	return mocks.registrations
}

func keysOf(registrations map[string]registration) []string {
	keys := make([]string, 0, len(registrations))
	for key := range registrations {
		keys = append(keys, key)
	}
	sort.Strings(keys)
	return keys
}

// keptResourceKeys are the random and tls resources that must survive the
// Hetzner teardown unchanged: pgbackrest-cipher-pass decrypts the B2
// PostgreSQL backups, and the PKI is reused on revival.
func keptResourceKeys() []string {
	keys := []string{
		"random:index/randomPassword:RandomPassword::postgres-jobs-password",
		"random:index/randomPassword:RandomPassword::pgbackrest-cipher-pass",
		"random:index/randomPassword:RandomPassword::grafana-admin-password",
		"tls:index/privateKey:PrivateKey::postgres-ca-key",
		"tls:index/selfSignedCert:SelfSignedCert::postgres-ca-certificate",
		"tls:index/privateKey:PrivateKey::ssh-host-ca-key",
		"tls:index/privateKey:PrivateKey::ssh-deploy-key",
		"tls:index/privateKey:PrivateKey::ssh-config-key",
	}
	for _, leaf := range []string{"postgres-server", "postgres-app-client", "postgres-jobs-client"} {
		keys = append(keys,
			"tls:index/privateKey:PrivateKey::"+leaf+"-key",
			"tls:index/certRequest:CertRequest::"+leaf+"-request",
			"tls:index/locallySignedCert:LocallySignedCert::"+leaf+"-certificate",
		)
	}
	for _, host := range []string{"ops", "app-1", "app-2", "db-primary"} {
		keys = append(keys, "tls:index/privateKey:PrivateKey::ssh-host-key-kamori-beta-"+host)
	}
	sort.Strings(keys)
	return keys
}

// hetznerResourceKeys are the resources and providers removed by `retired`.
func hetznerResourceKeys() []string {
	keys := []string{
		"pulumi:providers:hcloud::hetzner",
		"hcloud:index/network:Network::private-network",
		"hcloud:index/networkSubnet:NetworkSubnet::private-subnet",
		"hcloud:index/placementGroup:PlacementGroup::app-placement",
		"hcloud:index/firewall:Firewall::app-firewall",
		"hcloud:index/firewall:Firewall::database-firewall",
		"hcloud:index/firewall:Firewall::ops-firewall",
		"hcloud:index/volume:Volume::db-primary-data",
		"hcloud:index/zone:Zone::certificate-dns-zone",
		"hcloud:index/managedCertificate:ManagedCertificate::public-tls-certificate",
		"pulumi:providers:minio::hetzner-object-storage",
		"minio:index/s3Bucket:S3Bucket::dr-blobs",
		"pulumi:providers:porkbun::porkbun",
	}
	for _, name := range []string{"apex", "app", "api", "admin"} {
		for index := 1; index <= 3; index++ {
			keys = append(keys, fmt.Sprintf("porkbun:index/dnsRecord:DnsRecord::acme-delegation-%s-%d", name, index))
		}
	}
	sort.Strings(keys)
	return keys
}

// protectedWhilePaused is everything that carries Pulumi `protect` today.
func protectedWhilePaused() []string {
	keys := []string{
		"hcloud:index/volume:Volume::db-primary-data",
		"hcloud:index/zone:Zone::certificate-dns-zone",
		"hcloud:index/managedCertificate:ManagedCertificate::public-tls-certificate",
		"minio:index/s3Bucket:S3Bucket::dr-blobs",
	}
	for _, key := range hetznerResourceKeys() {
		if strings.Contains(key, "::acme-delegation-") {
			keys = append(keys, key)
		}
	}
	sort.Strings(keys)
	return keys
}

func pausedOrRetiringKeys() []string {
	keys := append(keptResourceKeys(), hetznerResourceKeys()...)
	sort.Strings(keys)
	return keys
}

func TestPausedProgramKeepsTodaysResourcesAndProtection(t *testing.T) {
	registrations := runProgramWithMocks(t, fullTestConfig("paused"))

	// 46 registrations plus the root stack are the 47 resources of the
	// October preview; default providers are not registered by the program.
	if got, want := keysOf(registrations), pausedOrRetiringKeys(); !slices.Equal(got, want) {
		t.Fatalf("paused resources = %v\nwant %v", got, want)
	}
	if len(registrations) != 46 {
		t.Fatalf("paused registrations = %d, want 46", len(registrations))
	}
	protected := protectedWhilePaused()
	for key, entry := range registrations {
		if want := slices.Contains(protected, key); entry.protected() != want {
			t.Errorf("%s protect = %v, want %v", key, entry.protected(), want)
		}
		if want := key == "hcloud:index/volume:Volume::db-primary-data"; entry.retained() != want {
			t.Errorf("%s retainOnDelete = %v, want %v", key, entry.retained(), want)
		}
	}
	for _, key := range []string{
		"hcloud:index/network:Network::private-network",
		"hcloud:index/zone:Zone::certificate-dns-zone",
		"hcloud:index/volume:Volume::db-primary-data",
	} {
		if !registrations[key].boolInput(t, "deleteProtection") {
			t.Errorf("%s deleteProtection = false while paused", key)
		}
	}
	if registrations["minio:index/s3Bucket:S3Bucket::dr-blobs"].boolInput(t, "forceDestroy") {
		t.Error("dr-blobs forceDestroy = true while paused")
	}
}

func TestRetiringProgramLiftsEveryProtectionAndDeletesNothing(t *testing.T) {
	registrations := runProgramWithMocks(t, fullTestConfig("retiring"))

	if got, want := keysOf(registrations), pausedOrRetiringKeys(); !slices.Equal(got, want) {
		t.Fatalf("retiring resources = %v\nwant %v", got, want)
	}
	for key, entry := range registrations {
		if entry.protected() || entry.retained() {
			t.Errorf("%s still protected=%v retainOnDelete=%v while retiring", key, entry.protected(), entry.retained())
		}
	}
	// What was protected must be unprotected explicitly, not by omission.
	for _, key := range protectedWhilePaused() {
		if protect := registrations[key].rpc.Protect; protect == nil || *protect {
			t.Errorf("%s does not set protect=false explicitly while retiring", key)
		}
	}
	volume := registrations["hcloud:index/volume:Volume::db-primary-data"]
	if retain := volume.rpc.RetainOnDelete; retain == nil || *retain {
		t.Error("db-primary-data does not set retainOnDelete=false explicitly while retiring")
	}
	for _, key := range []string{
		"hcloud:index/network:Network::private-network",
		"hcloud:index/zone:Zone::certificate-dns-zone",
		"hcloud:index/volume:Volume::db-primary-data",
	} {
		if registrations[key].boolInput(t, "deleteProtection") {
			t.Errorf("%s deleteProtection = true while retiring", key)
		}
	}
	if !registrations["minio:index/s3Bucket:S3Bucket::dr-blobs"].boolInput(t, "forceDestroy") {
		t.Error("dr-blobs forceDestroy = false while retiring")
	}
}

func TestRetiredProgramDeclaresOnlyTheKeptResourcesAndReadsNoProviderCredential(t *testing.T) {
	// No Hetzner, Porkbun, B2 runtime or application value is configured:
	// those credentials are revoked after the teardown, and later previews
	// must still work.
	retired := runProgramWithMocks(t, map[string]string{
		"kamori:deploymentMode":        "retired",
		"kamori:hostProvisioningPhase": "retire",
	})

	if got, want := keysOf(retired), keptResourceKeys(); !slices.Equal(got, want) {
		t.Fatalf("retired resources = %v\nwant %v", got, want)
	}
	if len(retired) != 21 {
		t.Fatalf("retired registrations = %d, want 21", len(retired))
	}
	if _, ok := retired["random:index/randomPassword:RandomPassword::pgbackrest-cipher-pass"]; !ok {
		t.Fatal("pgbackrest-cipher-pass is not declared while retired; the B2 PostgreSQL backups would become undecryptable")
	}
	for key := range retired {
		for _, prefix := range []string{"hcloud:", "minio:", "porkbun:", "pulumi:providers:"} {
			if strings.HasPrefix(key, prefix) {
				t.Errorf("retired program still declares %s", key)
			}
		}
	}

	// The kept resources must keep their URN (same name, top-level, default
	// provider) and every option and input, or Pulumi would replace them.
	paused := runProgramWithMocks(t, fullTestConfig("paused"))
	for _, key := range keptResourceKeys() {
		before, after := paused[key], retired[key]
		if after.rpc.Parent != testStackURN {
			t.Errorf("%s parent = %q, want the stack", key, after.rpc.Parent)
		}
		if after.rpc.Provider != "" {
			t.Errorf("%s uses explicit provider %q, want the default provider", key, after.rpc.Provider)
		}
		if got, want := resourceOptionsOf(after), resourceOptionsOf(before); !reflect.DeepEqual(got, want) {
			t.Errorf("%s options changed between paused and retired:\n got %+v\nwant %+v", key, got, want)
		}
		if !after.inputs.DeepEquals(before.inputs) {
			t.Errorf("%s inputs changed between paused and retired:\n got %v\nwant %v", key, after.inputs, before.inputs)
		}
	}
}

type comparableOptions struct {
	Parent                  string
	Provider                string
	Protect                 string
	RetainOnDelete          string
	DeleteBeforeReplace     bool
	IgnoreChanges           []string
	ReplaceOnChanges        []string
	AdditionalSecretOutputs []string
	Aliases                 int
	AliasURNs               []string
	Version                 string
	Dependencies            []string
}

func resourceOptionsOf(entry registration) comparableOptions {
	optional := func(value *bool) string {
		if value == nil {
			return "unset"
		}
		return strconv.FormatBool(*value)
	}
	dependencies := slices.Clone(entry.rpc.Dependencies)
	sort.Strings(dependencies)
	return comparableOptions{
		Parent:                  entry.rpc.Parent,
		Provider:                entry.rpc.Provider,
		Protect:                 optional(entry.rpc.Protect),
		RetainOnDelete:          optional(entry.rpc.RetainOnDelete),
		DeleteBeforeReplace:     entry.rpc.DeleteBeforeReplace,
		IgnoreChanges:           entry.rpc.IgnoreChanges,
		ReplaceOnChanges:        entry.rpc.ReplaceOnChanges,
		AdditionalSecretOutputs: entry.rpc.AdditionalSecretOutputs,
		Aliases:                 len(entry.rpc.Aliases),
		AliasURNs:               entry.rpc.AliasURNs,
		Version:                 entry.rpc.Version,
		Dependencies:            dependencies,
	}
}

func TestProgramRejectsTeardownModesOutsideTheRetirePhase(t *testing.T) {
	for _, mode := range []string{"retiring", "retired"} {
		for _, phase := range []string{"replace", "protect"} {
			config := fullTestConfig(mode)
			config["kamori:hostProvisioningPhase"] = phase
			encoded, err := json.Marshal(config)
			if err != nil {
				t.Fatal(err)
			}
			t.Setenv("PULUMI_CONFIG", string(encoded))
			mocks := &recordingMocks{registrations: map[string]registration{}}
			if err := pulumi.RunErr(program, pulumi.WithMocks(testProject, testStack, mocks)); err == nil {
				t.Errorf("deploymentMode %s with hostProvisioningPhase %s was accepted", mode, phase)
			}
			if len(mocks.registrations) != 0 {
				t.Errorf("deploymentMode %s with hostProvisioningPhase %s registered %d resources before failing", mode, phase, len(mocks.registrations))
			}
		}
	}
}

func TestActiveProgramKeepsTheKeptResourcesForRevival(t *testing.T) {
	for _, phase := range []string{"replace", "protect"} {
		config := fullTestConfig("active")
		config["kamori:hostProvisioningPhase"] = phase
		active := runProgramWithMocks(t, config)
		paused := runProgramWithMocks(t, fullTestConfig("paused"))
		if _, ok := active["hcloud:index/server:Server::db-primary"]; !ok {
			t.Fatalf("active/%s declares no database server", phase)
		}
		for _, key := range keptResourceKeys() {
			before, ok := paused[key]
			after, found := active[key]
			if !ok || !found {
				t.Fatalf("%s missing in active/%s or paused", key, phase)
			}
			if got, want := resourceOptionsOf(after), resourceOptionsOf(before); !reflect.DeepEqual(got, want) {
				t.Errorf("%s options differ between paused and active/%s:\n got %+v\nwant %+v", key, phase, got, want)
			}
			if !after.inputs.DeepEquals(before.inputs) {
				t.Errorf("%s inputs differ between paused and active/%s", key, phase)
			}
		}
	}
}
