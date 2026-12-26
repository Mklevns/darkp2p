# Pinned by tag and multi-arch index digest. To update, pick an exact
# 26.x.y-alpine3.xx tag (https://hub.docker.com/_/node/tags), then take the
# top-level "Digest:" line from:
#   docker buildx imagetools inspect node:<tag>
FROM node:26.15.1-alpine3.24@sha256:dd6f241b9c59c6b93629e3b597f4581a834bce342b9834a68cd6cb264abe113f

ENV NODE_ENV=production

WORKDIR /app

COPY package.json package-lock.json ./
# Install ws, then drop the package managers: the server needs only node.
# They are never run in production, and their bundled libraries (tar,
# cross-spawn, ...) would otherwise be shipped and flagged by the image scan.
# apk upgrade picks up Alpine fixes released after the base image was built.
RUN npm ci --omit=dev \
 && npm cache clean --force \
 && apk upgrade --no-cache \
 && rm -rf /usr/local/lib/node_modules /opt/yarn-* \
      /usr/local/bin/npm /usr/local/bin/npx /usr/local/bin/corepack \
      /usr/local/bin/yarn /usr/local/bin/yarnpkg /root/.npm

COPY server.js ./
COPY public ./public

USER node
EXPOSE 3000

HEALTHCHECK --interval=30s --timeout=3s --start-period=5s --retries=3 \
  CMD wget -qO- http://127.0.0.1:3000/health | grep -q "^ok$" || exit 1

CMD ["node", "server.js"]
