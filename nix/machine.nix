# SPDX-License-Identifier: AGPL-3.0-or-later
# A virtual machine of uflosc (https://uflosc.org) that is a server of aktujo, for `lib.machine` in flake.nix. TLS is
# uflosc's: its gateway takes the requests for the web address and passes them on to the port here.
{ lib, ... }:

{
  services.aktujo = {
    enable = true;
    settings.http = {
      listen = lib.mkDefault "0.0.0.0:8074";
      # The hosts of the cloud among themselves, the gateway one of them; no machine can send from there.
      trusted_proxies = lib.mkDefault [ "10.201.0.0/16" ];
    };
    backup.enable = lib.mkDefault true;
  };
  networking.firewall.allowedTCPPorts = [ 8074 ];
  systemd.tmpfiles.settings.aktujo-secrets."/var/lib/secrets".d.mode = "0711";

  # Every update leaves the system before it, for the way back: as many as fit where the machine starts from, and a month.
  boot.loader.systemd-boot.configurationLimit = lib.mkDefault 5;
  nix.gc = {
    automatic = lib.mkDefault true;
    options = lib.mkDefault "--delete-older-than 30d";
  };
}
