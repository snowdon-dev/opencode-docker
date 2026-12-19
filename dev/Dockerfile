ARG OPENCODE_IMAGE_URL=devsnowdon/opencode-docker:full-v1
FROM ${OPENCODE_IMAGE_URL}
ARG PROJECT_WORKSPACE
ARG PROJECT_WORKSPACE_PARENT=""
LABEL dev.snowdon.opencode.workspace="${PROJECT_WORKSPACE}"
LABEL dev.snowdon.opencode.workspace_parent="${PROJECT_WORKSPACE_PARENT}"


RUN go install mvdan.cc/sh/v3/cmd/shfmt@latest && \
    go install github.com/editorconfig-checker/editorconfig-checker/v3/cmd/editorconfig-checker@v3.11.2 && \
    ln -s "$(go env GOPATH)/bin/editorconfig-checker" /usr/local/bin/ec && \
    ln -s "$(go env GOPATH)/bin/editorconfig-checker" /usr/local/bin/editorconfig-checker && \
    ln -s "$(go env GOPATH)/bin/shfmt" /usr/local/bin/shfmt
