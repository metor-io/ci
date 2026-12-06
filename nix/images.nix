# OCI images for running metor-ci in containers, used by `example/k8s`.
#
# Both are tagged `dev` so a Kubernetes manifest can name them without knowing the Nix hash;
# import a new build and restart the pods to pick it up.
{
  pkgs,
  metor-ci,
}: let
  inherit (pkgs) dockerTools;

  # Tasks run as this user. Nix refuses to run single-user as anyone but the store's owner, and
  # tools such as initdb refuse root, so the runner image gives the store to an ordinary user.
  uid = 1000;
  gid = 1000;
  user = "metor";

  # The runner's base: Debian, pinned by digest, so tasks get a standard FHS system (glibc at
  # the usual paths, /usr/bin, apt for images built from this one) and prebuilt binaries run.
  # Refresh with `nix-prefetch-docker --image-name debian --image-tag trixie-slim --arch <arch>`.
  debian = dockerTools.pullImage {
    imageName = "debian";
    imageDigest = "sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0";
    finalImageName = "debian";
    finalImageTag = "trixie-slim";
    os = "linux";
    arch = pkgs.go.GOARCH;
    hash =
      {
        amd64 = "sha256-siieCH6f1cFrBwzjhDgb/zKpqvNejv01QYOlscSnUUQ=";
        arm64 = "sha256-w7Z1tpJoCa04U8hed8CC4zWb/i7fUB77btHjfwZsLUY=";
      }
      .${pkgs.go.GOARCH};
  };

  # What Debian's slim image lacks, from Nix, linked into /usr/local/bin. Debian provides bash,
  # coreutils, findutils, diffutils, grep, sed, awk, tar, gzip, which and hostname.
  tools = pkgs.buildEnv {
    name = "metor-ci-runner-tools";
    paths = with pkgs; [
      metor-ci
      # PID 1: reaps processes orphaned by killed tasks, which would otherwise stay zombies.
      tini
      xz
      procps
      less
      git
      openssh
      curl
      jq
      # For CI pipelines written in Python (`.ci/pipeline.py`); standard library only.
      python3Minimal
      # Single-user Nix, for jobs that build with `nix develop`.
      nix
    ];
    pathsToLink = ["/bin"];
  };

  cacert = "${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt";

  # Debian's users and groups plus the runner's, read from the base so they follow its pin.
  etc = pkgs.runCommand "metor-ci-runner-etc" {nativeBuildInputs = [pkgs.jq];} ''
    mkdir base
    tar -xf ${debian} -C base
    for layer in $(jq -r '.[0].Layers[]' base/manifest.json); do
      tar -xf "base/$layer" -C base etc/passwd etc/group 2>/dev/null || true
    done
    mkdir -p $out/etc/nix
    cp base/etc/passwd base/etc/group $out/etc/
    chmod u+w $out/etc/passwd $out/etc/group
    echo '${user}:x:${toString uid}:${toString gid}:metor-ci runner:/home/${user}:/bin/bash' >> $out/etc/passwd
    echo '${user}:x:${toString gid}:' >> $out/etc/group
    # No build users or sandbox: an unprivileged container can't create either.
    cat > $out/etc/nix/nix.conf <<EOF
    experimental-features = nix-command flakes
    build-users-group =
    sandbox = false
    substituters = https://cache.nixos.org
    trusted-public-keys = cache.nixos.org-1:6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY=
    EOF
  '';

  sslEnv = [
    "SSL_CERT_FILE=${cacert}"
    "NIX_SSL_CERT_FILE=${cacert}"
  ];
in {
  # The API server. Configured by a mounted config file (`METOR_CI_CONFIG`).
  server = dockerTools.buildLayeredImage {
    name = "metor-ci-server";
    tag = "dev";
    contents = [metor-ci pkgs.cacert dockerTools.fakeNss];
    config = {
      Entrypoint = ["${metor-ci}/bin/metor-ci"];
      Cmd = ["serve"];
      Env = sslEnv;
      ExposedPorts."8420/tcp" = {};
      User = "65534:65534";
    };
  };

  # The Cloudflare Tunnel connector, for exposing the webhook endpoint (example/k8s/github).
  cloudflared = dockerTools.buildLayeredImage {
    name = "cloudflared";
    tag = "dev";
    contents = [pkgs.cloudflared pkgs.cacert dockerTools.fakeNss];
    config = {
      Entrypoint = ["${pkgs.cloudflared}/bin/cloudflared"];
      Env = sslEnv;
      User = "65534:65534";
    };
  };

  # MinIO, the artifact store for the Kubernetes example (D204), with `mc` and a shell for the
  # hook that creates its bucket. The same build as the dev shell's.
  minio = dockerTools.buildLayeredImage {
    name = "metor-ci-minio";
    tag = "dev";
    contents = [pkgs.minio pkgs.minio-client pkgs.bashInteractive pkgs.coreutils dockerTools.fakeNss];
    config = {
      Entrypoint = ["${pkgs.minio}/bin/minio"];
      User = "65534:65534";
    };
  };

  # A runner. Tasks run inside it: Debian with the tools above, and a working single-user Nix.
  # The tools live in the Nix store, so they and the store sit in layers owned by the runner's
  # user rather than in Debian's directories, which only gain links.
  runner = dockerTools.buildLayeredImage {
    name = "metor-ci-runner";
    tag = "dev";
    fromImage = debian;
    inherit uid gid;
    uname = user;
    gname = user;
    # The Nix database, so `nix` in the container knows the store paths it was built with.
    extraCommands = ''
      export NIX_REMOTE=local?root=$PWD USER=nobody
      ${pkgs.buildPackages.nix}/bin/nix-store --load-db < ${pkgs.closureInfo {rootPaths = [tools];}}/registration
      ${pkgs.buildPackages.sqlite}/bin/sqlite3 nix/var/nix/db/db.sqlite \
        "UPDATE ValidPaths SET registrationTime = $SOURCE_DATE_EPOCH"
      mkdir -p nix/var/nix/gcroots/docker
      ln -s ${tools} nix/var/nix/gcroots/docker/tools
    '';
    fakeRootCommands = ''
      mkdir -p etc/ssl/certs usr/local/bin home/${user} work
      cp -r ${etc}/etc/. etc/
      # Where Debian's tools and prebuilt binaries look for CA certificates.
      ln -s ${cacert} etc/ssl/certs/ca-certificates.crt
      for f in ${tools}/bin/*; do ln -s "$f" usr/local/bin/; done
      chown ${toString uid}:${toString gid} home/${user} work
      # The Nix database is added in this layer as root; the store's owner must be able to
      # write it.
      chown -R ${toString uid}:${toString gid} nix
    '';
    config = {
      Entrypoint = ["/usr/local/bin/tini" "--" "/usr/local/bin/metor-ci"];
      Cmd = ["runner" "start"];
      User = "${toString uid}:${toString gid}";
      WorkingDir = "/home/${user}";
      Env =
        sslEnv
        ++ [
          "HOME=/home/${user}"
          "USER=${user}"
          "PATH=/home/${user}/.nix-profile/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
        ];
    };
  };
}
