# SPDX-License-Identifier: AGPL-3.0-or-later
# A server on NixOS (docs/server.md, "On NixOS"): `aktujo serve` with accounts at an OpenID provider, such as a kernoid, and
# everything in one folder. TLS is the proxy's, such as services.caddy.
{
  config,
  lib,
  pkgs,
  ...
}:

let
  cfg = config.services.aktujo;
  inherit (lib)
    getExe
    mkEnableOption
    mkIf
    mkOption
    optional
    types
    ;
  toml = pkgs.formats.toml { };
  configFile = toml.generate "aktujo.toml" cfg.settings;
  keyFolder = "/var/lib/aktujo-key";

  # The secret of the application goes from its file into the environment, and never into the Nix store.
  serve = pkgs.writeShellScript "aktujo-serve" ''
    set -eu
    ${lib.optionalString (cfg.oidc.clientSecretFile != null) ''
      AKTUJO__PROVIDER__CLIENT_SECRET=$(< "$CREDENTIALS_DIRECTORY/client-secret")
      export AKTUJO__PROVIDER__CLIENT_SECRET
    ''}
    exec ${getExe cfg.package} serve --config ${configFile}
  '';
in
{
  imports = [ ./backup.nix ];

  options.services.aktujo = {
    enable = mkEnableOption "aktujo, a server for documents";

    package = mkOption {
      type = types.package;
      description = "The program; the flake's module sets its own.";
    };

    publicUrl = mkOption {
      type = types.str;
      example = "https://docs.example.org";
      description = "Where people reach the server. It cannot be changed later: the spaces carry it.";
    };

    oidc = {
      issuer = mkOption {
        type = types.str;
        example = "https://id.example.org";
        description = "The OpenID provider people sign in with.";
      };
      clientId = mkOption {
        type = types.str;
        default = "aktujo";
        description = "The server's application at the provider. A kernoid gives it an id of its own.";
      };
      clientSecretFile = mkOption {
        type = types.nullOr types.externalPath;
        default = null;
        example = "/run/secrets/aktujo-oidc";
        description = ''
          A file with the application's secret, outside the Nix store; it may belong to root alone. Without it, a public
          client.
        '';
      };
      role = mkOption {
        type = types.nullOr types.str;
        default = null;
        example = "archivist";
        description = "The role at the provider that lets people in. Either this or `everyone`.";
      };
      everyone = mkOption {
        type = types.bool;
        default = false;
        description = "Lets in whoever can sign in at the provider. At one that is open to the world, that is the world.";
      };
    };

    dataDir = mkOption {
      type = types.externalPath;
      default = "/var/lib/aktujo";
      description = "The server's folder: the database and the originals. Nobody can read it without the key.";
    };

    keyFile = mkOption {
      type = types.nullOr types.externalPath;
      default = null;
      example = "/run/secrets/aktujo-key";
      description = ''
        A file with the server's key, 64 hexadecimal digits, outside the Nix store; it may belong to root alone. Without
        it, the server makes one at its first start, in ${keyFolder}/key. Keep a copy apart from the backups: without the
        key nobody can read them, with it everybody can.
      '';
    };

    settings = mkOption {
      type = types.submodule {
        freeformType = toml.type;
        options.http = {
          listen = mkOption {
            type = types.str;
            default = "127.0.0.1:8074";
            description = "The address it listens at, in plain HTTP: put a proxy with TLS in front.";
          };
          trusted_proxies = mkOption {
            type = types.listOf types.str;
            default = [
              "127.0.0.1/32"
              "::1/128"
            ];
            description = "The proxies whose headers about who asks are believed; they overwrite what a client sent of them.";
          };
        };
      };
      default = { };
      example = {
        log.filter = "info";
        provider.roles_claim = "roles";
      };
      description = "Everything else of server.toml. No secrets: it is written into the Nix store.";
    };
  };

  config = mkIf cfg.enable {
    assertions = [
      {
        assertion = (cfg.oidc.role != null) != cfg.oidc.everyone;
        message = "services.aktujo.oidc: who may come in? Either `role` names the role that lets people in, or `everyone = true`";
      }
      {
        assertion = !(cfg.settings.provider ? client_secret);
        message = "services.aktujo.settings.provider.client_secret would be in the Nix store: use services.aktujo.oidc.clientSecretFile";
      }
      {
        assertion = !(cfg.settings ? kernoid);
        message = "services.aktujo is for accounts at a provider; accounts of the server's own ([kernoid]) are not in this module";
      }
    ];

    services.aktujo.settings = {
      public_url = cfg.publicUrl;
      key_file =
        if cfg.keyFile == null then "${keyFolder}/key" else "/run/credentials/aktujo.service/key";
      data = cfg.dataDir;
      provider = {
        inherit (cfg.oidc) issuer everyone;
        client_id = cfg.oidc.clientId;
      }
      // lib.optionalAttrs (cfg.oidc.role != null) { inherit (cfg.oidc) role; };
    };

    users.users.aktujo = {
      isSystemUser = true;
      group = "aktujo";
    };
    users.groups.aktujo = { };

    systemd.tmpfiles.settings.aktujo.${cfg.dataDir}.d = {
      user = "aktujo";
      group = "aktujo";
      mode = "0700";
    };

    systemd.services.aktujo = {
      description = "aktujo";
      documentation = [ "https://aktujo.dev/server.html" ];
      wantedBy = [ "multi-user.target" ];
      wants = [ "network-online.target" ];
      after = [ "network-online.target" ];
      unitConfig.RequiresMountsFor = cfg.dataDir;
      serviceConfig = {
        ExecStart = serve;
        User = "aktujo";
        Group = "aktujo";
        UMask = "0077";
        LoadCredential =
          optional (cfg.oidc.clientSecretFile != null) "client-secret:${cfg.oidc.clientSecretFile}"
          ++ optional (cfg.keyFile != null) "key:${cfg.keyFile}";
        StateDirectory = mkIf (cfg.keyFile == null) (baseNameOf keyFolder);
        StateDirectoryMode = "0700";
        ReadWritePaths = [ cfg.dataDir ];
        # Also when it lost its database: it ends with an error then, and waits for it once started again. Five seconds
        # apart, its starts stay below systemd's limit (5 in 10 s), so that it is tried until the database is back.
        Restart = "on-failure";
        RestartSec = 5;
        # It answers what was asked for and finishes its work in the background.
        TimeoutStopSec = 90;
        # Only the server is asked to stop: it ends its processes at files itself.
        KillMode = "mixed";
        # A file that takes too much memory ends the process that reads it, not the server.
        OOMPolicy = "continue";

        ProtectSystem = "strict";
        ProtectHome = true;
        PrivateTmp = true;
        PrivateDevices = true;
        ProtectKernelTunables = true;
        ProtectKernelModules = true;
        ProtectKernelLogs = true;
        ProtectControlGroups = true;
        ProtectClock = true;
        ProtectHostname = true;
        ProtectProc = "invisible";
        RestrictNamespaces = true;
        RestrictRealtime = true;
        RestrictSUIDSGID = true;
        RestrictAddressFamilies = [
          "AF_INET"
          "AF_INET6"
          "AF_UNIX"
        ];
        LockPersonality = true;
        MemoryDenyWriteExecute = true;
        NoNewPrivileges = true;
        CapabilityBoundingSet = "";
        SystemCallArchitectures = "native";
        SystemCallFilter = [
          "@system-service"
          "~@privileged"
        ];
      };
    };
  };
}
