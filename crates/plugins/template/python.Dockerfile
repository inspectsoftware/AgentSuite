# Builds Python plugins (agentsuite-plugins, builder.rs).
FROM python:3.13-slim
RUN pip install --no-cache-dir componentize-py==0.25.1
