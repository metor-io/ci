"""The CI pipeline for this repository.

.ci/main.toml runs this from the pushed commit; it creates one job per unit that runs in
parallel and reports its own status. Run it anywhere else to print the jobs instead.
"""

from metor_ci import submit
from steps import nix_job, nix_task

# The runner's work dir is <work_dir>/jobs/<id>; the target dir sits beside the jobs, so it
# survives them and later builds on the same runner are incremental. Tools turn color off
# when their output isn't a terminal, so ask for it.
# CARGO_BUILD_JOBS caps rustc and linker processes: uncapped, linking the test binaries ran 16
# linkers at once and starved the node (plan 12).
CARGO = (
    "export CARGO_TERM_COLOR=always CARGO_BUILD_JOBS=8"
    ' CARGO_TARGET_DIR="$METOR_CI_WORKDIR/../../cache/target"'
)


def cargo(id, script, **kw):
    return nix_task(id, f"{CARGO}\n{script}", **kw)


submit(
    [
        nix_job(
            "build",
            [
                cargo("build", "cargo build --workspace --all-targets --locked"),
                cargo(
                    "clippy",
                    "cargo clippy --workspace --all-targets --locked",
                    depends_on=["build"],
                ),
                # The suite must not see this job's token or the live server's URL, and it
                # starts its own Postgres in the checkout.
                cargo(
                    "test",
                    "unset $(compgen -e | grep '^METOR_CI_')\n"
                    "just db-up\n"
                    "trap 'just db-down' EXIT\n"
                    "cargo nextest run --workspace --locked --no-fail-fast",
                    depends_on=["clippy"],
                ),
            ],
        ),
        nix_job("web", [cargo("web", "just web\nls -lh dist")]),
    ]
)
