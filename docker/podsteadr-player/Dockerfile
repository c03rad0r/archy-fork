# ---- build ----
FROM docker.io/library/node@sha256:db9a3a15e8e8e2adbaf1e1c3d93dfb04c2e294bdd027490addb2391b8e61cc6a AS build
WORKDIR /build
COPY package*.json ./
RUN npm ci
COPY . .
# Root deploys (own port, no reverse-proxy prefix) leave this unset and default to '/'.
ARG VITE_BASE=/
ENV VITE_BASE=$VITE_BASE
RUN npm run build

# ---- runtime ----
# Unprivileged nginx (uid 101, no capabilities needed to serve :8097), with the
# njs module the /fips/ gateway uses.
FROM docker.io/nginxinc/nginx-unprivileged@sha256:f5116ed4606f3eb015dd4a8e28cb9b351476dc0ad4bc6e9f93b19cec130cdf03
COPY nginx.conf /etc/nginx/nginx.conf
COPY njs/fips.js /etc/nginx/njs/fips.js
COPY --from=build /build/dist /usr/share/nginx/html
COPY .archipelago-source-commit .archipelago-source-tree /usr/share/doc/podsteadr-player/
EXPOSE 8097
HEALTHCHECK --interval=30s --timeout=5s --retries=3 \
    CMD wget -qO- http://localhost:8097/healthz >/dev/null || exit 1
