{
  description = "GPUI development environment";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    { nixpkgs, rust-overlay, ... }:
    let
      inherit (nixpkgs) lib;
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "aarch64-darwin"
      ];
    in
    {
      devShells = lib.genAttrs systems (
        system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
          inherit (pkgs.stdenv.hostPlatform) isDarwin isLinux;
          rustBin = rust-overlay.lib.mkRustBin { } pkgs;
          toolchain = (rustBin.fromRustupToolchainFile ./rust-toolchain.toml).override (old: {
            extensions = old.extensions ++ [
              "rust-analyzer"
              "rust-src"
            ];
          });

          # The display backend and wgpu load these libraries at runtime.
          runtimeLibraries = [
            pkgs.wayland
            pkgs.vulkan-loader
            pkgs.libglvnd
          ];

          # Expose host xcrun ahead of nixpkgs' xcbuild stub so
          # gpui_renderer_metal can invoke Apple's metal and metallib tools.
          hostXcrun = pkgs.runCommandLocal "host-xcrun" { } ''
            mkdir -p "$out/bin"
            ln -s /usr/bin/xcrun "$out/bin/xcrun"
          '';
        in
        {
          default = pkgs.mkShell {
            packages = [
              toolchain
            ]
            ++ lib.optionals isDarwin [
              hostXcrun
            ]
            ++ lib.optionals isLinux [
              pkgs.dbus
              pkgs.pkg-config
            ];

            buildInputs = lib.optionals isLinux [
              pkgs.fontconfig
              pkgs.libxcb
              pkgs.libxkbcommon
            ];

            env = {
              RUST_SRC_PATH = "${toolchain}/lib/rustlib/src/rust/library";
            }
            // lib.optionalAttrs isLinux {
              NIX_NO_SELF_RPATH = "1";
              NIX_LDFLAGS = "-rpath ${lib.makeLibraryPath runtimeLibraries}";
            };

            # Let host xcrun and gpui_renderer_metal resolve Xcode's SDK;
            # nixpkgs' cc/ld wrappers fall back to the Nix apple-sdk on their own.
            shellHook = lib.optionalString isDarwin ''
              unset DEVELOPER_DIR SDKROOT
            '';
          };
        }
      );
    };
}
