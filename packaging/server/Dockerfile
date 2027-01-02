# The container of dfv-server (docs/SERVER.md). build.sh makes the folder it is built from, which holds `root`, the
# files as they lie in it, and `work`, which is empty:
#
#     packaging/server/build.sh image
#
# The base by its hash, for amd64 and arm64, as gcr.io gave it for cc-debian13:nonroot on 2027-01-01. It holds a C
# library, libgcc, libstdc++ and no shell.
FROM gcr.io/distroless/cc-debian13:nonroot@sha256:147226966a55b5d45e282d5c504872f2b0abcc2ef2a3a7eba44f8e175f872bdd
COPY root/ /
COPY --chown=65532:65532 --chmod=0700 work/ /work/
# Every address of the container: without a token the server refuses to start so.
ENV DFV_SERVER_LISTEN=0.0.0.0:8790 DFV_SERVER_WORK=/work
VOLUME /work
EXPOSE 8790
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s CMD ["/usr/bin/dfv-server", "check"]
ENTRYPOINT ["/usr/bin/dfv-server"]
