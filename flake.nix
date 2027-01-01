# SPDX-License-Identifier: AGPL-3.0-or-later
# aktujo for Nix: the program, a NixOS module for a server (docs/server.md, "On NixOS") and its test in virtual machines.
# The inputs are at least 14 days old, like every dependency, but kernoid.
{
  description = "aktujo – your documents, kept safe";

  inputs = {
    # nixos-unstable of 2026-12-09
    nixpkgs.url = "github:NixOS/nixpkgs/f13cc2263db2091fb4650f8029eb334455cbde33";
    # 2026-12-09; for the toolchain rust-toolchain.toml names, which is newer than nixpkgs' own.
    rust-overlay = {
      url = "github:oxalica/rust-overlay/0e754f122e4ba67a11066ca5e6c469e421a083cc";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    # Only for the test, where people sign in with it: the version kernoid's crates have in Cargo.toml.
    kernoid = {
      url = "github:kernoid/kernoid/v0.13.3";
      inputs.nixpkgs.follows = "nixpkgs";
      inputs.rust-overlay.follows = "rust-overlay";
    };
    # For a virtual machine on its hypervisor (`lib.machine`) and the test of that: its files alone.
    uflosc = {
      url = "https://github.com/uflosc/uflosc/archive/refs/tags/v0.2.0.tar.gz";
      flake = false;
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      rust-overlay,
      kernoid,
      uflosc,
    }:
    let
      inherit (nixpkgs) lib;
      each = lib.genAttrs [
        "aarch64-linux"
        "x86_64-linux"
        "aarch64-darwin"
      ];
    in
    {
      packages = each (
        system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
          # The Rust that rust-toolchain.toml names.
          toolchain = (rust-overlay.lib.mkRustBin { } pkgs).fromRustupToolchainFile ./rust-toolchain.toml;
        in
        rec {
          aktujo = pkgs.callPackage ./nix/package.nix {
            rustPlatform = pkgs.makeRustPlatform {
              cargo = toolchain;
              rustc = toolchain;
            };
          };
          default = aktujo;
        }
      );

      # services.aktujo; the package defaults to this flake's.
      nixosModules.default =
        { pkgs, ... }:
        {
          imports = [ ./nix/module.nix ];
          services.aktujo.package = lib.mkDefault self.packages.${pkgs.stdenv.hostPlatform.system}.aktujo;
        };

      # A server as a virtual machine on a hypervisor of uflosc: `machine "x86_64-linux" [ modules ]`, a system for
      # nixosConfigurations. In its config.system.build are uflosc-image, what the hypervisor makes the machine from, and
      # toplevel, for its updates.
      lib.machine =
        platform: modules:
        lib.nixosSystem {
          modules = [
            { nixpkgs.hostPlatform = platform; }
            # It imports a file of nixpkgs by pkgs.path, which Nix copies to the store first, and `nix flake check --no-build`
            # does not. The input itself is there.
            (
              { pkgs, ... }@args:
              import "${uflosc}/nix/image.nix" (
                args
                // {
                  pkgs = pkgs // {
                    path = nixpkgs.outPath;
                  };
                }
              )
            )
            "${uflosc}/nix/guest.nix"
            self.nixosModules.default
            ./nix/machine.nix
          ]
          ++ modules;
        };

      # On a Mac the machines run there too; a Linux builder has to build them.
      checks = each (
        system:
        let
          linux = builtins.replaceStrings [ "darwin" ] [ "linux" ] system;
          test =
            module:
            nixpkgs.legacyPackages.${system}.testers.runNixOSTest {
              imports = [ module ];
              node.pkgs = lib.mkForce nixpkgs.legacyPackages.${linux};
              defaults.imports = [
                self.nixosModules.default
                kernoid.nixosModules.kernoid
              ];
            };
        in
        {
          nixos = test ./nix/test.nix;
        }
        // lib.optionalAttrs (system == linux) {
          # KVM inside KVM.
          uflosc = test (
            import ./nix/test-uflosc.nix {
              inherit uflosc;
              machine = self.lib.machine linux;
            }
          );
        }
      );

      formatter = each (system: nixpkgs.legacyPackages.${system}.nixfmt);
    };
}
