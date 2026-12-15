# NixOS module for the Maksut Python sandbox host side.
#
# Declares gVisor (`runsc`), registers it as a Docker runtime, and runs the
# narrow supervisor unit. Build the pinned image first:
#   docker build -f packaging/python-sandbox.Dockerfile -t maksut-python-sandbox:v1 .
# Then enable `python_sandbox.enabled = true` in config.toml only after
# `docker info --format '{{json .Runtimes}}'` lists runsc and the hostile
# suite passes (`MAKSUT_SANDBOX_RUNSC=1`.
{ pkgs, config, lib, ... }:
{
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
        "--image maksut-python-sandbox:v1"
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
}
