# syntax=docker/dockerfile:1
#
# CachyOS image that can run `makepkg` on packaging/arch/PKGBUILD as an ordinary user, with
# pacman's own Rust toolchain (no rustup). Used by scripts/cachyos-e2e.sh.
FROM cachyos/cachyos:latest
# pacman's hook sandbox needs privileges an unprivileged container lacks
RUN sed -i '/^\[options\]/a DisableSandboxNetwork' /etc/pacman.conf \
    && pacman -Syu --noconfirm --needed rust namcap \
    && useradd -m builder \
    && echo 'builder ALL=(ALL) NOPASSWD: ALL' > /etc/sudoers.d/builder \
    && rm -rf /var/cache/pacman/pkg/*
USER builder
RUN mkdir -p /home/builder/.cargo
WORKDIR /home/builder
