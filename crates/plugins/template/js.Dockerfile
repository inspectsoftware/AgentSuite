# Builds JavaScript plugins (agentsuite-plugins, builder.rs).
FROM node:24-slim
RUN npm install -g --no-fund --no-audit @bytecodealliance/jco@1.39.0 @bytecodealliance/componentize-js@0.23.0
