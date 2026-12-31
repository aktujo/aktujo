# SPDX-License-Identifier: AGPL-3.0-or-later
# services.aktujo.backup (docs/server.md, "On NixOS"): every night the server's folder, while it runs, and then encrypted to
# another machine; the key to a place of its own. And the command aktujo-restore, the way back.
{
  config,
  lib,
  pkgs,
  ...
}:

let
  cfg = config.services.aktujo;
  inherit (cfg) backup;
  inherit (lib) mkOption optional types;
  data = toString cfg.dataDir;
  to = toString backup.to;
  key = if cfg.keyFile == null then "/var/lib/aktujo-key/key" else toString cfg.keyFile;

  # Somewhere restic brings something, encrypted here first.
  place = what: {
    repository = mkOption {
      type = types.nullOr types.str;
      default = null;
      example = "rest:https://backup.example.org/aktujo";
      description = "Where restic brings ${what}: another machine. Made there if it is missing.";
    };
    passwordFile = mkOption {
      type = types.nullOr types.externalPath;
      default = null;
      example = "/var/lib/secrets/restic";
      description = "The file with the password it is encrypted with; it may belong to root alone. Keep it elsewhere, too: without it nothing can be read.";
    };
    environmentFile = mkOption {
      type = types.nullOr types.externalPath;
      default = null;
      description = "A file with what restic needs to log in there, such as RESTIC_REST_USERNAME and RESTIC_REST_PASSWORD.";
    };
  };

  # The other machine may be busy with the copies just then, such as deleting old ones: wait for it.
  wait = "--retry-lock=30m";
  restic = from: {
    inherit (from) repository passwordFile environmentFile;
    initialize = true;
    extraBackupArgs = [ wait ];
    checkOpts = [ wait ];
    runCheck = true;
    # After each backup, not at a time of its own.
    timerConfig = null;
  };

  make = pkgs.writeShellApplication {
    name = "aktujo-make-backup";
    runtimeInputs = [
      pkgs.coreutils
      pkgs.findutils
      pkgs.rsync
      pkgs.sqlite
    ];
    text = ''
      umask 077
      cd ${lib.escapeShellArg to}
      rm -rf .new
      mkdir .new
      # An original never changes once it has its name, so another name for it is a copy that takes no room; on another
      # file system it is copied. What is deleted meanwhile (24) is no error.
      originals() {
        rsync --archive --exclude=/.unfinished --link-dest=${lib.escapeShellArg "${data}/originals"} \
          ${lib.escapeShellArg "${data}/originals/"} .new/originals/ || [ $? = 24 ]
      }
      # Before the database, for what is deleted while it is read, and after it, for what is new by then.
      originals
      sqlite3 ${lib.escapeShellArg "${data}/aktujo.db"} ".timeout 60000" ".backup .new/aktujo.db"
      [ "$(sqlite3 .new/aktujo.db 'PRAGMA integrity_check')" = ok ]
      originals
      ${lib.getExe cfg.package} --version > .new/version
      sync --file-system .new

      if [ -e latest ]; then
        mv latest "aktujo-$(date --utc --reference=latest/version +%Y%m%dT%H%M%SZ)"
      fi
      mv .new latest
      find . -mindepth 1 -maxdepth 1 -name 'aktujo-*' | sort | head -n -${toString (backup.keep - 1)} | xargs --no-run-if-empty rm -rf
    '';
  };

  restore = pkgs.writeShellApplication {
    name = "aktujo-restore";
    runtimeInputs = [
      pkgs.coreutils
      pkgs.rsync
      pkgs.sqlite
      config.systemd.package
    ];
    text = ''
      from="" yes=""
      for argument in "$@"; do
        case "$argument" in
          --yes) yes=1 ;;
          -*) from="" && break ;;
          *) from="$argument" ;;
        esac
      done
      if [ -z "$from" ]; then
        echo "aktujo-restore [--yes] FOLDER: puts back a backup, such as ${to}/latest" >&2
        exit 2
      fi
      [ "$(id -u)" = 0 ] || { echo "aktujo-restore: only root can do this" >&2; exit 1; }
      from=$(realpath "$from")
      [ -d "$from/originals" ] || { echo "$from has no originals" >&2; exit 1; }
      [ "$(sqlite3 "$from/aktujo.db" 'PRAGMA integrity_check')" = ok ]
      [ -s ${lib.escapeShellArg key} ] || { echo "There is no ${key}: without the key of this backup nobody can read it." >&2; exit 1; }

      echo "This stops aktujo and puts back $(cat "$from/version") of $(date --reference="$from/version")."
      echo "What came in since then is lost."
      if [ -z "$yes" ]; then
        read -r -p "Go on? Type yes: " answer
        [ "$answer" = yes ] || exit 1
      fi

      systemctl stop aktujo.service
      install -d --owner=aktujo --group=aktujo --mode=0700 ${lib.escapeShellArg data}
      cd ${lib.escapeShellArg data}
      # Beside what is there: originals the database does not know do no harm.
      rsync --archive --chown=aktujo:aktujo --link-dest="$from/originals" "$from/originals/" originals/
      # The database there was stays until the next time, under another name.
      for file in aktujo.db aktujo.db-wal aktujo.db-shm; do
        rm -f "before-$file"
        if [ -e "$file" ]; then mv "$file" "before-$file"; fi
      done
      install --owner=aktujo --group=aktujo --mode=0600 "$from/aktujo.db" aktujo.db
      # It waits for the lease of the server in the backup, a good minute.
      systemctl start aktujo.service
      echo "aktujo starts with the backup, which takes up to two minutes. The database from before is ${data}/before-aktujo.db."
    '';
  };
in
{
  options.services.aktujo.backup = {
    enable = lib.mkEnableOption "a backup of the server's folder every night";
    to = mkOption {
      type = types.externalPath;
      default = "/var/backup/aktujo";
      description = "The folder of the backups on this machine. On the file system of `dataDir` the originals take no room twice.";
    };
    keep = mkOption {
      type = types.ints.positive;
      default = 7;
      description = "How many of the newest backups stay on this machine.";
    };
    startAt = mkOption {
      type = types.str;
      default = "02:30";
      description = "When, as systemd.time(7) writes it.";
    };
    onFailure = mkOption {
      type = types.listOf types.str;
      default = [ ];
      example = [ "tell-me@%n.service" ];
      description = "Units of systemd to start when a backup or a copy of it fails, such as one that sends a message.";
    };
    elsewhere = place "each new backup" // {
      forget = mkOption {
        type = types.listOf types.str;
        default = [ ];
        example = [ "--keep-daily 14" ];
        description = ''
          What stays there, as `restic forget` takes it; empty, everything. Better the other machine does this and lets this
          one only add: who breaks in here cannot delete the backups then.
        '';
      };
    };
    key = place "the server's key, apart from the rest";
  };

  config = lib.mkIf (cfg.enable && backup.enable) {
    assertions = [
      {
        assertion = backup.elsewhere.repository != null -> backup.elsewhere.passwordFile != null;
        message = "services.aktujo.backup.elsewhere needs a passwordFile";
      }
      {
        assertion = backup.key.repository != null -> backup.key.passwordFile != null;
        message = "services.aktujo.backup.key needs a passwordFile";
      }
      {
        assertion =
          backup.key.repository != null
          ->
            backup.key.repository != backup.elsewhere.repository
            && backup.key.passwordFile != backup.elsewhere.passwordFile;
        message = "services.aktujo.backup.key: the key never lies with what it opens; give it another repository and another password";
      }
    ];

    environment.systemPackages = [ restore ];

    systemd.tmpfiles.settings.aktujo-backup.${to}.d = {
      user = "aktujo";
      group = "aktujo";
      mode = "0700";
    };

    systemd.services.aktujo-backup = {
      description = "Backup of aktujo";
      documentation = [ "https://aktujo.dev/server.html#backups" ];
      startAt = backup.startAt;
      onSuccess =
        optional (backup.elsewhere.repository != null) "restic-backups-aktujo.service"
        ++ optional (backup.key.repository != null) "restic-backups-aktujo-key.service";
      inherit (backup) onFailure;
      unitConfig.RequiresMountsFor = [
        data
        to
      ];
      serviceConfig = {
        Type = "oneshot";
        ExecStart = lib.getExe make;
        User = "aktujo";
        Group = "aktujo";
        Nice = 10;
        IOSchedulingClass = "idle";
        # Not "strict" with ReadWritePaths: each of these is a mount of its own then, and no file has names in two of them.
        ProtectSystem = "full";
        ProtectHome = true;
        PrivateTmp = true;
        PrivateDevices = true;
        PrivateNetwork = true;
        ProtectKernelTunables = true;
        ProtectKernelModules = true;
        ProtectKernelLogs = true;
        ProtectControlGroups = true;
        ProtectClock = true;
        ProtectHostname = true;
        RestrictNamespaces = true;
        RestrictRealtime = true;
        RestrictSUIDSGID = true;
        LockPersonality = true;
        NoNewPrivileges = true;
        CapabilityBoundingSet = "";
        SystemCallArchitectures = "native";
      };
    };
    systemd.timers.aktujo-backup.timerConfig.Persistent = true;

    services.restic.backups = {
      aktujo = lib.mkIf (backup.elsewhere.repository != null) (
        restic backup.elsewhere
        // {
          paths = [ "${to}/latest" ];
          # A new name for a file counts as a change of it; its content is the same.
          extraBackupArgs = [
            wait
            "--ignore-ctime"
          ];
          pruneOpts = lib.optionals (backup.elsewhere.forget != [ ]) ([ wait ] ++ backup.elsewhere.forget);
        }
      );
      aktujo-key = lib.mkIf (backup.key.repository != null) (
        restic backup.key
        // {
          paths = [ key ];
          # Of a link restic would keep where it leads, not the key.
          backupPrepareCommand = ''
            if [ -L ${lib.escapeShellArg key} ] || [ ! -s ${lib.escapeShellArg key} ]; then
              echo "${key} is a link or empty: the key would not be in the backup" >&2
              exit 1
            fi
          '';
        }
      );
    };
    systemd.services.restic-backups-aktujo = lib.mkIf (backup.elsewhere.repository != null) {
      inherit (backup) onFailure;
    };
    systemd.services.restic-backups-aktujo-key = lib.mkIf (backup.key.repository != null) {
      inherit (backup) onFailure;
    };
  };
}
