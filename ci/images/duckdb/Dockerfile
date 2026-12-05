# CLOACINA-T-1374: the image `cloacina-ci-duckdb`. It holds files only: the
# `target` folders that ci/images/duckdb/build.sh made (DuckDB compiled from
# the source in the crate `libduckdb-sys`), and the crates that cargo
# downloaded. A job copies them out (.github/actions/ci-image); no container
# runs from this image.
#
# The build context is the folder that ci/images/push-data.sh makes:
#   workspace/   goes to the checkout of the job
#   cargo/       goes to ~/.cargo of the job
# The step reads the two layers from the registry in this order: do not
# change the order of the two COPY lines, and add no line.
FROM scratch
COPY workspace /workspace
COPY cargo /cargo
