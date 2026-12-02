FROM almalinux:8.10@sha256:768bedc30fe0a536adb0a65d2eddb7caad364e514fbddd0ae9e026975f590342

RUN dnf install -y --setopt=install_weak_deps=False --enablerepo=powertools \
      gcc-toolset-14-gcc glibc-static curl tar gzip patch util-linux findutils gawk diffutils \
    && dnf clean all \
    && ln -sf gcc /opt/rh/gcc-toolset-14/root/usr/bin/cc
ENV PATH=/opt/rh/gcc-toolset-14/root/usr/bin:$PATH
