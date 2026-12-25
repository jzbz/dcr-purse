{
  description = "From-scratch Rust implementation of the Decred wallet daemon (dcrwallet)";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { self, nixpkgs }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "aarch64-darwin"
      ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});

      cargoToml = nixpkgs.lib.importTOML ./Cargo.toml;

      mkDcrPurse =
        pkgs:
        let
          inherit (pkgs) lib;
          rustPackages = pkgs.rustPackages_1_100 or pkgs.rustPackages;
        in
        rustPackages.rustPlatform.buildRustPackage {
          pname = "dcr-purse";
          version = cargoToml.workspace.package.version;

          src = self;
          cargoLock = {
            lockFile = ./Cargo.lock;
            outputHashes = {
              "dcroxide-addrmgr-0.1.0" = "sha256-4uhschDybuv/m/2Tq6FYlIL0/3TbYLGi6Ju2HV8oBIM=";
            };
          };

          env.PURSE_RELEASE_BUILD = "1";

          cargoBuildFlags = [
            "-p"
            "dcr-purse"
            "-p"
            "purse-tools"
          ];

          cargoTestFlags = [
            "-p"
            "dcr-purse"
            "-p"
            "purse-tools"
            "--lib"
          ];

          postInstall = ''
            install -Dm644 sample-dcr-purse.conf \
              $out/share/doc/dcr-purse/sample-dcr-purse.conf
          '';

          meta = {
            description = "From-scratch Rust implementation of the Decred wallet daemon (dcrwallet)";
            homepage = "https://github.com/jzbz/dcr-purse";
            license = lib.licenses.isc;
            mainProgram = "dcr-purse";
            platforms = lib.platforms.unix;
          };
        };
    in
    {
      packages = forAllSystems (pkgs: rec {
        dcr-purse = mkDcrPurse pkgs;
        default = dcr-purse;
      });

      overlays.default = final: _prev: {
        dcr-purse = mkDcrPurse final;
      };

      devShells = forAllSystems (
        pkgs:
        let
          rustPackages = pkgs.rustPackages_1_100 or pkgs.rustPackages;
        in
        {
          default = pkgs.mkShell {
            inputsFrom = [ self.packages.${pkgs.stdenv.hostPlatform.system}.dcr-purse ];
            packages = [
              rustPackages.clippy
              rustPackages.rustfmt
            ];
          };
        }
      );

      formatter = forAllSystems (pkgs: pkgs.nixfmt);
    };
}
