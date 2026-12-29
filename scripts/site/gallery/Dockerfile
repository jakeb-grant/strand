# What gallery.sh draws the films with: compose.py's numpy and OpenCV, and
# ffmpeg. In a container so that its memory can be capped.
FROM ubuntu:24.04@sha256:fe81560990fae86dc4743202b2cb4d3df98d0bcf949173cecef15ce1127ef852
RUN apt-get update && apt-get install -y --no-install-recommends ffmpeg python3-numpy python3-opencv \
 && rm -rf /var/lib/apt/lists/*
