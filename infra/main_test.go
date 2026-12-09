package main

import (
	"strings"
	"testing"
)

func TestLoadBalancerAlgorithmUsesProviderWireValue(t *testing.T) {
	if loadBalancerAlgorithm != "least_connections" {
		t.Fatalf("loadBalancerAlgorithm = %q, want provider wire value %q", loadBalancerAlgorithm, "least_connections")
	}
}

func TestDefaultServerTypesMatchTheProductionArchitecture(t *testing.T) {
	tests := map[string]string{
		"app":      defaultAppServerType,
		"ops":      defaultOpsServerType,
		"database": defaultDatabaseServerType,
	}
	wants := map[string]string{
		"app":      "cx23",
		"ops":      "cx23",
		"database": "cx33",
	}
	for role, got := range tests {
		if got != wants[role] {
			t.Errorf("default %s server type = %q, want %q", role, got, wants[role])
		}
	}
}

func TestHostProvisioningPhaseIsExplicitlyBounded(t *testing.T) {
	for _, phase := range []string{hostProvisioningRetire, hostProvisioningReplace, hostProvisioningProtect} {
		if err := validateHostProvisioningPhase(phase); err != nil {
			t.Fatalf("valid phase %q rejected: %v", phase, err)
		}
	}
	if err := validateHostProvisioningPhase("destroy"); err == nil {
		t.Fatal("unknown destructive phase was accepted")
	}
}

func TestDeploymentModeIsExplicitlyBounded(t *testing.T) {
	for _, mode := range []string{deploymentModeActive, deploymentModePaused, deploymentModeRetiring, deploymentModeRetired} {
		if err := validateDeploymentMode(mode); err != nil {
			t.Fatalf("valid deployment mode %q rejected: %v", mode, err)
		}
	}
	if err := validateDeploymentMode("destroyed"); err == nil {
		t.Fatal("unknown deployment mode was accepted")
	}
}

func TestPausedDeploymentRemovesRuntimeAndProtectsDatabaseVolume(t *testing.T) {
	lifecycle := deploymentLifecycleFor(deploymentModePaused, hostProvisioningRetire)
	if lifecycle.active {
		t.Fatal("paused deployment unexpectedly provisions runtime resources")
	}
	if lifecycle.runtimeProtected {
		t.Fatal("absent paused runtime unexpectedly has protection enabled")
	}
	if !lifecycle.volumeProtected {
		t.Fatal("paused deployment does not protect the retained database volume")
	}
}

func TestRetirePhaseUnprotectsActiveRuntimeBeforePause(t *testing.T) {
	lifecycle := deploymentLifecycleFor(deploymentModeActive, hostProvisioningRetire)
	if !lifecycle.active {
		t.Fatal("retire phase removed runtime before deletion protection was disabled")
	}
	if lifecycle.runtimeProtected || lifecycle.volumeProtected {
		t.Fatal("retire phase did not disable active runtime and volume protection")
	}
}

func TestDeploymentLifecycleCoversEveryModeAndPhase(t *testing.T) {
	tests := []struct {
		mode  string
		phase string
		want  deploymentLifecycle
	}{
		{deploymentModeActive, hostProvisioningRetire, deploymentLifecycle{active: true, hetzner: true, durableProtected: true, volumeRetained: true}},
		{deploymentModeActive, hostProvisioningReplace, deploymentLifecycle{active: true, hetzner: true, durableProtected: true, volumeRetained: true}},
		{deploymentModeActive, hostProvisioningProtect, deploymentLifecycle{active: true, runtimeProtected: true, volumeProtected: true, hetzner: true, durableProtected: true, volumeRetained: true}},
		{deploymentModePaused, hostProvisioningRetire, deploymentLifecycle{volumeProtected: true, hetzner: true, durableProtected: true, volumeRetained: true}},
		{deploymentModeRetiring, hostProvisioningRetire, deploymentLifecycle{hetzner: true, forceDestroyBucket: true}},
		{deploymentModeRetired, hostProvisioningRetire, deploymentLifecycle{}},
	}
	for _, test := range tests {
		if got := deploymentLifecycleFor(test.mode, test.phase); got != test.want {
			t.Errorf("lifecycle for %s/%s = %+v, want %+v", test.mode, test.phase, got, test.want)
		}
	}
}

func TestRetiringModeLiftsEveryHetznerProtection(t *testing.T) {
	lifecycle := deploymentLifecycleFor(deploymentModeRetiring, hostProvisioningRetire)
	if !lifecycle.hetzner {
		t.Fatal("retiring deletes Hetzner resources before their protection is lifted")
	}
	if lifecycle.active {
		t.Fatal("retiring recreates the runtime")
	}
	if lifecycle.durableProtected || lifecycle.volumeProtected || lifecycle.volumeRetained {
		t.Fatalf("retiring keeps a protection: %+v", lifecycle)
	}
	if !lifecycle.forceDestroyBucket {
		t.Fatal("retiring does not let the DR bucket be deleted with its objects")
	}
}

func TestRetiredModeDeclaresNoHetznerResources(t *testing.T) {
	lifecycle := deploymentLifecycleFor(deploymentModeRetired, hostProvisioningRetire)
	if lifecycle.hetzner || lifecycle.active {
		t.Fatalf("retired still declares Hetzner resources: %+v", lifecycle)
	}
}

func TestRetiringAndRetiredRequireRetirePhase(t *testing.T) {
	for _, mode := range []string{deploymentModeRetiring, deploymentModeRetired} {
		if err := validateDeploymentPhase(mode, hostProvisioningRetire); err != nil {
			t.Fatalf("%s with the retire phase rejected: %v", mode, err)
		}
		for _, phase := range []string{hostProvisioningReplace, hostProvisioningProtect} {
			if err := validateDeploymentPhase(mode, phase); err == nil {
				t.Fatalf("%s with the %s phase was accepted", mode, phase)
			}
		}
	}
	for _, mode := range []string{deploymentModeActive, deploymentModePaused} {
		for _, phase := range []string{hostProvisioningRetire, hostProvisioningReplace, hostProvisioningProtect} {
			if err := validateDeploymentPhase(mode, phase); err != nil {
				t.Fatalf("%s with the %s phase rejected: %v", mode, phase, err)
			}
		}
	}
}

func TestOnlyReplacePhaseAdoptsChangedImmutableUserData(t *testing.T) {
	tests := map[string]hostLifecycle{
		hostProvisioningRetire:  {protected: false, replaceUserData: false},
		hostProvisioningReplace: {protected: false, replaceUserData: true},
		hostProvisioningProtect: {protected: true, replaceUserData: false},
	}
	for phase, want := range tests {
		if got := hostLifecycleForPhase(phase); got != want {
			t.Errorf("host lifecycle for %s = %+v, want %+v", phase, got, want)
		}
	}
}

func TestDatabaseVolumeSizeCannotDropBelowRecoveryFloor(t *testing.T) {
	for _, size := range []int{minimumDatabaseVolumeGB, 160, 1024} {
		if err := validateDatabaseVolumeSizeGB(size); err != nil {
			t.Fatalf("valid database volume size %d rejected: %v", size, err)
		}
	}
	for _, size := range []int{0, 80, minimumDatabaseVolumeGB - 1} {
		if err := validateDatabaseVolumeSizeGB(size); err == nil {
			t.Fatalf("unsafe database volume size %d accepted", size)
		}
	}
}

func TestApiRateLimitIsSetOnce(t *testing.T) {
	env := renderCloudEnv(cloudEnvSecrets{}, "https://synthetic.test", "synthetic", "synthetic")
	var lines []string
	for _, line := range strings.Split(env, "\n") {
		if strings.HasPrefix(line, "KAMORI_API_RATE_LIMIT_PER_MINUTE=") {
			lines = append(lines, line)
		}
	}
	if len(lines) != 1 || lines[0] != "KAMORI_API_RATE_LIMIT_PER_MINUTE=1200" {
		t.Fatalf("API rate limit lines = %q, want exactly KAMORI_API_RATE_LIMIT_PER_MINUTE=1200", lines)
	}
}
