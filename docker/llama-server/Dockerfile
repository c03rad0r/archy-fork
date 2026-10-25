# CPU-only development candidate. No model is bundled or downloaded.
# Base-image digest qualification remains a release gate.
FROM docker.io/ubuntu:24.04 AS build
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates git cmake make gcc-14 g++-14 \
    && rm -rf /var/lib/apt/lists/*
ENV CC=gcc-14 CXX=g++-14
WORKDIR /src
# llama.cpp b9860, immutable source revision.
RUN git init . \
    && git remote add origin https://github.com/ggml-org/llama.cpp.git \
    && git fetch --depth 1 origin fdb1db877c526ec90f668eca1b858da5dba85560 \
    && git checkout --detach FETCH_HEAD \
    && test "$(git rev-parse HEAD)" = fdb1db877c526ec90f668eca1b858da5dba85560 \
    && cmake -S . -B build -DCMAKE_BUILD_TYPE=Release \
       -DGGML_NATIVE=OFF -DBUILD_SHARED_LIBS=OFF \
       -DLLAMA_BUILD_TESTS=OFF -DLLAMA_BUILD_UI=OFF -DLLAMA_USE_PREBUILT_UI=OFF \
       -DLLAMA_OPENSSL=OFF \
    && cmake --build build --target llama-server -j2

FROM docker.io/ubuntu:24.04
RUN apt-get update && apt-get install -y --no-install-recommends libgomp1 libstdc++6 curl \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/build/bin/llama-server /usr/local/bin/llama-server
ENV LLAMA_ARG_HOST=0.0.0.0 LLAMA_ARG_PORT=8080
WORKDIR /tmp
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/llama-server"]
