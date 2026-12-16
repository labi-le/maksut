# NixOS module for the Maksut Python sandbox host side.
#
# Declares gVisor (`runsc`), registers it as a Docker runtime, and runs the
# narrow supervisor unit. Build the pinned image first and read its immutable ID:
#   docker build -f packaging/python-sandbox.Dockerfile -t maksut-python-sandbox:v1 .
#   docker image inspect --format '{{.Id}}' maksut-python-sandbox:v1
# Set `services.maksut-python-sandbox.image` to that `sha256:<id>` (or a
# `name@sha256:<digest>` reference); mutable tags are rejected, the probe checks
# the digest, and containers run with `--pull=never`.
# Then enable `python_sandbox.enabled = true` in config.toml only after
# `docker info --format '{{json .Runtimes}}'` lists runsc and the hostile
# suite passes (`MAKSUT_SANDBOX_RUNSC=1`, `MAKSUT_SANDBOX_IMAGE=sha256:<id>`,
# with `maksut-python-sandbox.service` stopped; restart it after testing).
# Public-only TCP/UDP egress is opt-in: set
# `services.maksut-python-sandbox.publicEgress = true` here and
# `python_sandbox.public_egress = true` in config.toml only after the
# `MAKSUT_SANDBOX_PUBLIC_EGRESS=1` hostile matrix passes on the host; both
# sides must be enabled, otherwise Python refuses public calls. Public calls
# receive only the supervisor-owned root 0444 resolv.conf (nameserver
# 192.168.1.1) read-only at /etc/resolv.conf.
{ pkgs, config, lib, ... }:
{
  options.services.maksut-python-sandbox.image = lib.mkOption {
    type = lib.types.str;
    description = "Digest-pinned sandbox image reference (sha256:<id> or name@sha256:<digest>).";
  };
  options.services.maksut-python-sandbox.publicEgress = lib.mkOption {
    type = lib.types.bool;
    default = false;
    description = "Enable the fail-closed public-only IPv4 TCP/UDP egress network and nftables firewall policy.";
  };
  options.services.maksut-python-sandbox.hostPublicIPs = lib.mkOption {
    type = lib.types.listOf lib.types.str;
    default = [ ];
    description = "Explicit external/public IPv4 addresses of this host denied in nftables forward before public egress allow. Must be non-empty when publicEgress is enabled; upstream-NAT hairpin addresses cannot be autodetected (production sets 93.100.194.40 in its host config).";
  };

  config = {
    assertions = [
      {
        assertion = !config.services.maksut-python-sandbox.publicEgress || config.services.maksut-python-sandbox.hostPublicIPs != [ ];
        message = "services.maksut-python-sandbox.hostPublicIPs must be explicitly non-empty when publicEgress is enabled";
      }
    ];
    virtualisation.docker.enable = true;

    virtualisation.docker.daemon.settings.runtimes.runsc = {
      path = "${pkgs.gvisor}/bin/runsc";
    };

    systemd.services.maksut-python-sandbox = {
      description = "Maksut disposable Python sandbox supervisor";
      after = [ "docker.service" ];
      requires = [ "docker.service" ];
      wantedBy = [ "multi-user.target" ];

      serviceConfig = {
        Type = "simple";
        Environment = [
          "MAKSUT_SANDBOX_PUBLIC_EGRESS=${lib.boolToString config.services.maksut-python-sandbox.publicEgress}"
          "MAKSUT_SANDBOX_HOST_PUBLIC_IPS=${lib.concatStringsSep "," config.services.maksut-python-sandbox.hostPublicIPs}"
        ];
        ExecStart = lib.concatStringsSep " " [
          "${pkgs.python3}/bin/python3"
          "/home/labile/projects/maksut/tools/python_sandbox_supervisor.py"
          "--socket /run/maksut-python-sandbox/sandbox.sock"
          "--image ${config.services.maksut-python-sandbox.image}"
          "--docker-bin ${config.virtualisation.docker.package}/bin/docker"
          "--nft-bin ${pkgs.nftables}/bin/nft"
          "--socket-mode 0666"
        ];
        RuntimeDirectory = "maksut-python-sandbox";
        RuntimeDirectoryMode = "0755";
        RuntimeDirectoryPreserve = "yes";
        Restart = "on-failure";
        RestartSec = 5;
        NoNewPrivileges = true;
      };
    };
  };
}
