# The build server's disks sync slowly and dpkg syncs after every package, so both stages use eatmydata to skip that.

# Ubuntu 22.04 keeps the glibc that Linux users need low.
FROM buildpack-deps:22.04 AS linux
RUN apt-get update && apt-get install -y --no-install-recommends eatmydata \
	&& DEBIAN_FRONTEND=noninteractive eatmydata apt-get install -y --no-install-recommends \
	libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev patchelf xdg-utils \
	&& rm -rf /var/lib/apt/lists/*
COPY --from=oven/bun:1 /usr/local/bin/bun /usr/local/bin/bun

# Ubuntu 22.04's MinGW linker makes 64-bit programs that crash on start.
FROM buildpack-deps:trixie AS windows
RUN apt-get update && apt-get install -y --no-install-recommends eatmydata \
	&& DEBIAN_FRONTEND=noninteractive eatmydata apt-get install -y --no-install-recommends \
	g++-mingw-w64-x86-64 nsis \
	&& rm -rf /var/lib/apt/lists/*
# unrar spells these headers the way Windows does, where case doesn't matter.
RUN cd /usr/x86_64-w64-mingw32/include && ln -s powrprof.h PowrProf.h && ln -s wbemidl.h Wbemidl.h
COPY --from=oven/bun:1 /usr/local/bin/bun /usr/local/bin/bun
