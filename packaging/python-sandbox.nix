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
{ pkgs, config, lib, ... }:
{
  options.services.maksut-python-sandbox.image = lib.mkOption {
    type = lib.types.str;
    description = "Digest-pinned sandbox image reference (sha256:<id> or name@sha256:<digest>).";
  };

  config = {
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
        ExecStart = lib.concatStringsSep " " [
          "${pkgs.python3}/bin/python3"
          "/home/labile/projects/maksut/tools/python_sandbox_supervisor.py"
          "--socket /run/maksut-python-sandbox/sandbox.sock"
          "--image ${config.services.maksut-python-sandbox.image}"
          "--docker-bin ${config.virtualisation.docker.package}/bin/docker"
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
