# The compiler image of the Build Jobs e2e lane, with the lane's test CA in its
# CA store (CLOACINA-T-1487). The git server of the lane serves HTTPS with a
# certificate of that CA, and the fetch step trusts only the image's store.
# Build context: the folder of `scripts/build_jobs_e2e.py --make-test-ca`.
ARG BASE
FROM ${BASE}
COPY ca.crt /usr/local/share/ca-certificates/cloacina-build-jobs-e2e-test-ca.crt
RUN update-ca-certificates
