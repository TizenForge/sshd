{
  description = "TizenForge SSH: an SSH server for your TV, with SFTP, Python 3 with pip, and strace";

  inputs = {
    loader.url = "git+https://github.com/TizenForge/loader.git";
    platform = {
      url = "git+https://github.com/TizenForge/platform.git";
      inputs.loader.follows = "loader";
    };
  };

  outputs =
    {
      self,
      loader,
      platform,
    }:
    let
      pkgs = loader.inputs.nixpkgs.legacyPackages.x86_64-linux;
      # The app library of the unsigned command, which a new loader process starts, and timeout, which the firmware does not have.
      programs = pkgs.runCommand "tizenforge-ssh-programs" { nativeBuildInputs = [ loader.lib.toolchain pkgs.binutils ]; } ''
        mkdir -p $out/bin
        tv-cc -O2 -Wall -Wextra -Werror -shared -fPIC -o $out/libunsigned.so ${./csrc/unsigned.c}
        tv-cc -O2 -Wall -Wextra -Werror -fPIE -pie -o $out/bin/timeout ${./csrc/timeout.c}
        readelf -h $out/libunsigned.so | grep -q 'soft-float ABI'
        readelf -h $out/bin/timeout | grep -q 'soft-float ABI'
      '';
      # strace for the loader context. The loader replaces execve in-process, so the kernel sends no exec event.
      strace = pkgs.stdenvNoCC.mkDerivation {
        pname = "tizenforge-strace";
        inherit (pkgs.strace) version src;
        patches = [ ./nix/strace-loader.patch ];
        nativeBuildInputs = [ loader.lib.toolchain pkgs.binutils ];
        configureFlags = [
          "--host=arm-linux-gnueabi"
          "--enable-mpers=no"
          "--without-libunwind"
        ];
        CC = "tv-cc";
        CC_FOR_BUILD = "host-cc";
        AR = "tv-ar";
        RANLIB = "tv-ranlib";
        CFLAGS = "-O2 -fPIE";
        LDFLAGS = "-pie";
        # Zig gives the Linux headers precedence over -isystem, so use -I for the bundled UAPI headers.
        postPatch = ''
          substituteInPlace configure src/Makefile.in --replace-fail "-isystem" "-I"
        '';
        buildPhase = ''
          runHook preBuild
          make -j$NIX_BUILD_CORES
          runHook postBuild
        '';
        installPhase = ''
          runHook preInstall
          install -Dm755 src/strace $out/bin/strace
          readelf -h $out/bin/strace | grep -q 'soft-float ABI'
          readelf -h $out/bin/strace | grep -q 'DYN'
          runHook postInstall
        '';
      };
      # The standalone CPython build has the soft-float ABI of the TV. Its libpython uses dynamic TLS, so python.c starts it.
      pythonRelease = "20261215";
      pythonVersion = "3.14.11";
      python = pkgs.stdenvNoCC.mkDerivation {
        pname = "tizenforge-python";
        version = pythonVersion;
        src = pkgs.fetchurl {
          url = "https://github.com/astral-sh/python-build-standalone/releases/download/${pythonRelease}/cpython-${pythonVersion}%2B${pythonRelease}-armv7-unknown-linux-gnueabi-install_only_stripped.tar.gz";
          hash = "sha256-VQHyLj1zdxynaszdeuGFLxwd86Db45oCZsD3PIThhqs=";
          name = "cpython-${pythonVersion}-${pythonRelease}.tar.gz";
        };
        nativeBuildInputs = [
          loader.lib.toolchain
          loader.lib.glibcCheck
          pkgs.binutils
          pkgs.python314
        ];
        dontFixup = true;
        buildPhase = ''
          runHook preBuild
          tv-cc -O2 -Wall -Wextra -Werror -fPIE -pie -DPYTHON_LIBRARY='"libpython3.14.so.1.0"' -o python3 ${./csrc/python.c}
          runHook postBuild
        '';
        installPhase = ''
          runHook preInstall
          install -Dm755 python3 $out/bin/python3
          install -Dm755 python3 $out/bin/python
          mkdir -p $out/lib
          cp lib/libpython3.14.so.1.0 lib/libncursesw.so.6 $out/lib/
          cp -r lib/python3.14 $out/lib/python3.14
          (
            cd $out/lib/python3.14
            rm -rf test idlelib tkinter turtledemo turtle.py config-3.14-*
            rm -f lib-dynload/_tkinter.* lib-dynload/_xxtestfuzz.* lib-dynload/xxsubtype.*
            find . -name __pycache__ -prune -exec rm -rf {} +
          )
          # The installer changes the file times, so the bytecode must not depend on them.
          python3.14 -I -m compileall -q -j $NIX_BUILD_CORES --invalidation-mode unchecked-hash \
            -s $out -x 'lib2to3/tests|bad_coding|badsyntax' $out/lib/python3.14
          runHook postInstall
        '';
        doInstallCheck = true;
        installCheckPhase = ''
          runHook preInstallCheck
          tv-glibc-check ${loader.lib.tv.glibc} $out
          find $out -type f \( -name '*.so*' -o -path '*/bin/*' \) | while read -r file; do
            readelf -hW "$file" | grep 'soft-float ABI' > /dev/null
            if readelf -drW "$file" | grep -E 'STATIC_TLS|R_ARM_TLS_TPOFF32'; then
              echo "$file: the loader does not support static TLS" >&2
              exit 1
            fi
          done
          runHook postInstallCheck
        '';
      };
      pythonLicenses = pkgs.runCommand "tizenforge-python-licenses" {
        # Only the full archive has the license files of the bundled libraries, for example OpenSSL and SQLite.
        src = pkgs.fetchurl {
          url = "https://github.com/astral-sh/python-build-standalone/releases/download/${pythonRelease}/cpython-${pythonVersion}%2B${pythonRelease}-armv7-unknown-linux-gnueabi-lto-full.tar.zst";
          hash = "sha256-ZXPtNdCLl4CC72typyfVBfpjNh10KEqIOpgR29dROtw=";
          name = "cpython-${pythonVersion}-${pythonRelease}-full.tar.zst";
        };
        nativeBuildInputs = [ pkgs.zstd ];
      } ''
        mkdir $out
        tar --zstd -xf $src --strip-components=2 -C $out python/licenses
        cat > $out/SOURCE.txt <<EOF
        CPython ${pythonVersion} is the build ${pythonRelease} of https://github.com/astral-sh/python-build-standalone, without changes.
        The LICENSE files are the licenses of CPython and of the libraries in the build.
        EOF
      '';
      straceLicenses = pkgs.runCommand "tizenforge-strace-licenses" { } ''
        mkdir $out
        tar -xf ${pkgs.strace.src} --strip-components=1 -C $out strace-${pkgs.strace.version}/COPYING strace-${pkgs.strace.version}/LGPL-2.1-or-later
        cp ${./nix/strace-loader.patch} $out/strace-loader.patch
        cat > $out/SOURCE.txt <<EOF
        strace ${pkgs.strace.version} is built from ${pkgs.strace.src.url} with strace-loader.patch.
        The build also changes -isystem to -I in configure and src/Makefile.in, as flake.nix in the source shows.
        EOF
      '';
      stub = pkgs.runCommand "tizenforge-tool-stub" { nativeBuildInputs = [ loader.lib.toolchain ]; } ''
        mkdir -p $out
        tv-cc -O2 -Wall -Wextra -Werror -shared -o $out/libtool.so ${./csrc/tool.c}
      '';
      # An optional package that sshd finds by its ID. The folder files has the commands in bin.
      tool =
        {
          prefix,
          name,
          version,
          files,
          licenses,
        }:
        loader.lib.nativeApp {
          repository = "https://github.com/TizenForge/sshd";
          tag = "v${(pkgs.lib.importTOML ./Cargo.toml).workspace.package.version}";
          licenses.${name} = licenses;
          prebuilt = "${stub}/libtool.so";
          id = "sshd.tools.${name}";
          name = "SSH ${name}";
          service = true;
          extraFiles = [
            {
              source = "${files}";
              # Smack lets an app without root read only the shared folder of another package.
              target = "shared/res/app";
            }
          ];
          inherit prefix version;
        };
      tools =
        { prefix }:
        {
          python3 = tool {
            inherit prefix;
            name = "python3";
            version = pythonVersion;
            files = python;
            licenses = pythonLicenses;
          };
          strace = tool {
            inherit prefix;
            name = "strace";
            version = "${pkgs.lib.versions.majorMinor strace.version}.0";
            files = strace;
            licenses = straceLicenses;
          };
        };
      fonts = pkgs.runCommand "ssh-fonts" { } ''
        install -Dm444 -t $out \
          ${pkgs.lexend}/share/fonts/truetype/lexend/deca/LexendDeca-{Regular,SemiBold}.ttf \
          ${pkgs.jetbrains-mono}/share/fonts/truetype/JetBrainsMono-SemiBold.ttf
      '';
      package =
        {
          prefix,
          # With root, sshd listens on port 22 and the shells run as root. Without it, the port is 2222 and the shells run as
          # the user of the apps.
          root ? false,
        }:
        let
          # tizenforge-ssh-core finds the variant by this ID.
          id = if root then "sshd.root" else "sshd.user";
          name = if root then "SSH (Root)" else "SSH (User)";
          ui = loader.lib.nativeApp {
            workspace = ./.;
            package = "tizenforge-ssh-ui";
            inherit platform;
            inherit id name prefix;
          };
        in
        loader.lib.nativeApp {
          workspace = ./.;
          package = "tizenforge-sshd";
          inherit platform;
          appId = "${prefix}.${id}.service";
          # The launcher finds the banner beside the square icon.
          icon = ./icon.png;
          service = true;
          # Only root can turn on the autostart of the TV. Startup of TizenForge System also starts the service without it.
          onBoot = true;
          autoRestart = true;
          context = if root then "root" else "owner";
          # A user session has the privileges of its package, so request all public ones for development on the TV.
          # The root service does not use them. Its screen has no root and needs appmanager.launch to start the service.
          privileges = if root then [ "appmanager.launch" ] else import ./nix/public-privileges.nix;
          repository = "https://github.com/TizenForge/sshd";
          # The tests connect with the OpenSSH client, scp and sftp.
          testInputs = [ pkgs.openssh ];
          extraFiles = [
            {
              source = "${programs}/libunsigned.so";
              target = "res/app/libunsigned.so";
            }
            {
              source = "${programs}/bin/timeout";
              target = "shared/res/app/bin/timeout";
            }
            {
              source = fonts;
              target = "res/app/fonts";
            }
            {
              source = ./banner.png;
              target = "shared/res/${id}-banner.png";
            }
          ];
          licenses = {
            "LexendDeca-OFL.txt" = "${pkgs.lexend.src}/OFL.txt";
            "JetBrainsMono-OFL.txt" = "${pkgs.jetbrains-mono.src}/OFL.txt";
            "THIRD-PARTY-ui.txt" = "${ui.licenseFolder}/THIRD-PARTY.txt";
          };
          # Without this key, AMD shows a network error for a launch while the TV has no network.
          metadata."http://samsung.com/tv/metadata/use.network" = "false";
          # The UI must be the first entry: Tizen can start another app of the package instead of a service in this place.
          extraApps = [
            {
              appId = "${prefix}.${id}.ui";
              inherit name;
              icon = "${id}.png";
              library = "${ui.native}/libtizenforge_ssh_ui.so";
              metadata."http://samsung.com/tv/metadata/use.network" = "false";
            }
          ];
          # The Startup page of the TizenForge app shows this name, with a mark for root.
          name = "SSH Service";
          inherit id prefix;
        };
      prefix = "io.github.tizenforge";
      user = package { inherit prefix; };
      root = package {
        inherit prefix;
        root = true;
      };
    in
    {
      lib = { inherit package tools; };
      packages.x86_64-linux = {
        default = user;
        inherit (user) debug;
        inherit user root;
      }
      // tools { inherit prefix; };
      checks.x86_64-linux = user.checks // { inherit user root; } // tools { inherit prefix; };
      apps.x86_64-linux = user.apps;
      devShells.x86_64-linux.default = loader.devShells.x86_64-linux.default;
      formatter.x86_64-linux = loader.formatter.x86_64-linux;
    };
}
