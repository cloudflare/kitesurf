# QEMU with its plugin interface, which the packages of Linux distributions leave out, and the plugin
# that counts. `setup.mjs` puts QEMU's source next to this file. The programs are for x86-64, on any host.

FROM debian:trixie-slim AS build
RUN apt-get update && apt-get install -y --no-install-recommends \
  bzip2 gcc libc6-dev libglib2.0-dev ninja-build pkg-config python3 python3-venv xz-utils
COPY qemu.tar.xz /
RUN mkdir /qemu && tar xf /qemu.tar.xz -C /qemu --strip-components=1
WORKDIR /qemu
RUN ./configure --target-list=x86_64-linux-user --enable-plugins --disable-docs --disable-tools \
  --disable-werror && ninja -C build qemu-x86_64
COPY blocks.c /
RUN gcc -std=c11 -O2 -Wall -Wextra -Werror -Wno-unused-parameter -shared -fPIC -Iinclude/plugins \
  $(pkg-config --cflags glib-2.0) -o /blocks.so /blocks.c

FROM debian:trixie-slim
RUN dpkg --add-architecture amd64 && apt-get update && apt-get install -y --no-install-recommends \
  libglib2.0-0t64 libatomic1:amd64 libc6:amd64 libstdc++6:amd64 && rm -rf /var/lib/apt/lists/*
COPY --from=build /qemu/build/qemu-x86_64 /usr/local/bin/
COPY --from=build /blocks.so /usr/local/lib/
