# CLOACINA-T-1374: the image `cloacina-ci-deps`. It holds files only: the
# `target` folder that ci/images/deps/build.sh made, and the crates that
# cargo downloaded. A job copies them out (.github/actions/ci-image); no
# container runs from this image.
#
# The build context is the folder that ci/images/push-data.sh makes:
#   workspace/   goes to the checkout of the job
#   cargo/       goes to ~/.cargo of the job
# The step reads the two layers from the registry in this order: do not
# change the order of the two COPY lines, and add no line.
FROM scratch
COPY workspace /workspace
COPY cargo /cargo
