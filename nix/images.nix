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

  etc = pkgs.runCommand "metor-ci-runner-etc" {} ''
    mkdir -p $out/etc/nix
    cat > $out/etc/passwd <<EOF
    root:x:0:0:root:/root:/bin/bash
    ${user}:x:${toString uid}:${toString gid}:metor-ci runner:/home/${user}:/bin/bash
    nobody:x:65534:65534:nobody:/var/empty:/bin/false
    EOF
    cat > $out/etc/group <<EOF
    root:x:0:
    ${user}:x:${toString gid}:
    nogroup:x:65534:
    EOF
    echo 'hosts: files dns' > $out/etc/nsswitch.conf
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
    "SSL_CERT_FILE=${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt"
    "NIX_SSL_CERT_FILE=${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt"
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

  # A runner. Tasks run inside it, so it carries a shell, the usual tools and a working
  # single-user Nix for jobs that build with `nix develop`.
  runner = dockerTools.buildLayeredImageWithNixDb {
    name = "metor-ci-runner";
    tag = "dev";
    inherit uid gid;
    uname = user;
    gname = user;
    contents = with pkgs; [
      metor-ci
      etc
      # PID 1: reaps processes orphaned by killed tasks, which would otherwise stay zombies.
      tini
      bashInteractive
      coreutils
      findutils
      diffutils
      gnugrep
      gnused
      gawk
      gnutar
      gzip
      xz
      which
      hostname
      procps
      less
      git
      openssh
      curl
      jq
      # For CI pipelines written in Python (`.ci/pipeline.py`); standard library only.
      python3Minimal
      cacert
      nix
      dockerTools.usrBinEnv
      dockerTools.binSh
    ];
    fakeRootCommands = ''
      mkdir -p tmp home/${user} work
      chmod 1777 tmp
      chown ${toString uid}:${toString gid} home/${user} work
      # The Nix database is added in this layer as root; the store's owner must be able to
      # write it.
      chown -R ${toString uid}:${toString gid} nix
    '';
    enableFakechroot = false;
    config = {
      Entrypoint = ["${pkgs.tini}/bin/tini" "--" "${metor-ci}/bin/metor-ci"];
      Cmd = ["runner" "start"];
      User = "${toString uid}:${toString gid}";
      WorkingDir = "/home/${user}";
      Env =
        sslEnv
        ++ [
          "HOME=/home/${user}"
          "USER=${user}"
          "PATH=/home/${user}/.nix-profile/bin:/bin:/usr/bin"
        ];
    };
  };
}
