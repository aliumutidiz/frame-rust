# Fedora package of frame-rust. This is a template: linux/packaging/build-rpm.sh replaces the
# @...@ fields (the version comes from Cargo.toml) and runs rpmbuild. The source RPM it writes
# holds the filled-in spec and can be rebuilt on its own, for example by mock or COPR.
#
# Cargo downloads the locked crates during the build, so the build needs network access
# (mock: --enable-network, COPR: "enable internet access").

# The programs are stripped by Cargo and common.sh, so there is nothing to put in debuginfo.
%global debug_package %{nil}
# GCC LTO objects of native dependencies (aws-lc-sys, ring) cannot be linked by Rust. Cargo does
# its own thin LTO.
%global _lto_cflags %{nil}
# Annobin records the full source file names of C objects in an ELF note, which the path
# remapping of common.sh cannot rewrite: the programs would name the builder's folders.
%undefine _annotated_build

Name:           frame-rust
Version:        @VERSION@
Release:        1%{?dist}
Summary:        Animated desktop wallpapers for Wayland (experimental)
Summary(vi):    Hình nền động cho màn hình nền trên Wayland (thử nghiệm)

# GPL-3.0-only is the program. Statically linked or embedded in it: the Symphonia decoders
# (MPL-2.0) and the desktop widget fonts (OFL-1.1); see THIRD_PARTY_NOTICES.txt. The other
# Rust crates have permissive licences.
License:        GPL-3.0-only AND MPL-2.0 AND OFL-1.1
URL:            https://github.com/aliumutidiz/frame-rust
Source0:        %{url}/archive/v%{version}/%{name}-%{version}.tar.gz
ExclusiveArch:  x86_64

BuildRequires:  cargo >= 1.85
BuildRequires:  rust >= 1.85
BuildRequires:  gcc
BuildRequires:  gcc-c++
BuildRequires:  make
BuildRequires:  pkgconf-pkg-config
BuildRequires:  ca-certificates
BuildRequires:  alsa-lib-devel
BuildRequires:  wayland-devel
BuildRequires:  webkit2gtk4.1-devel
BuildRequires:  gtk3-devel
BuildRequires:  ImageMagick
# For the checks.
BuildRequires:  desktop-file-utils
BuildRequires:  appstream

# rpm finds the linked libraries itself. These are loaded at run time with dlopen. The soname
# form of libmpv is also satisfied by the mpv-libs of RPM Fusion.
Requires:       libmpv.so.2()(64bit)
Requires:       libEGL.so.1()(64bit)
Requires:       libvulkan.so.1()(64bit)
Requires:       libwayland-egl.so.1()(64bit)
# Web wallpapers refuse to run without the WebKit sandbox helpers.
Requires:       bubblewrap
Requires:       xdg-dbus-proxy
Requires:       xdg-utils
Requires:       ca-certificates
# Fallback font of the text in scene wallpapers.
Requires:       dejavu-sans-fonts
Requires:       hicolor-icon-theme

# Weak, so that a system with another Vulkan driver (NVIDIA) is not forced to take Mesa's.
Recommends:     mesa-vulkan-drivers
Recommends:     mesa-va-drivers
Recommends:     libva-intel-media-driver
# Web wallpapers on layer-shell desktops, and audio visualisers.
Recommends:     gtk-layer-shell
Recommends:     pulseaudio-libs
# YouTube wallpapers. A path, so that either ffmpeg-free or RPM Fusion's ffmpeg satisfies it.
Recommends:     yt-dlp
Recommends:     /usr/bin/ffmpeg
# Media playback in web wallpapers.
Recommends:     gstreamer1-plugins-good
Recommends:     gstreamer1-plugins-bad-free
Recommends:     gstreamer1-plugin-libav
# Tray icon on GNOME.
Recommends:     (gnome-shell-extension-appindicator if gnome-shell)
# QtWayland Compositor for the KDE Plasma wallpaper plugin.
Suggests:       qt6-qtwayland

%global ext_uuid frame-rust@zamiul-rashid.github.io
%global plasma_id io.github.frame_rust.wallpaper
%global app_id io.github.frame_rust.Manager

%description
Plays scene, video, GIF, image, Live2D, stream and web wallpapers behind the
desktop icons.

Includes the GNOME Shell extension that GNOME sessions need, and the KDE Plasma
6 wallpaper plugin. The extension stays off until you enable it: log in again,
then run "gnome-extensions enable %{ext_uuid}".

%description -l vi
Phát hình nền dạng cảnh, video, GIF, hình ảnh, Live2D, phát trực tuyến và web phía sau các
biểu tượng trên màn hình nền.

Kèm tiện ích mở rộng GNOME Shell mà phiên GNOME cần, và plugin hình nền KDE Plasma 6. Tiện
ích mở rộng vẫn tắt cho đến khi bạn bật: đăng nhập lại, rồi chạy
"gnome-extensions enable %{ext_uuid}".

%prep
%autosetup

%build
# The distribution's flags, without debug information that would only be stripped again.
export RUSTFLAGS="%{?build_rustflags} -Cdebuginfo=0 -Cstrip=symbols"
. linux/packaging/common.sh
build_binaries

%install
export SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-$(date +%%s)}"
. linux/packaging/common.sh
# Already built: this only points common.sh at the programs.
FRAME_UI_BIN="$TARGET_DIR/release/frame-ui" FRAME_TOOLS_BIN="$TARGET_DIR/release/frame-tools" \
    build_binaries
install_tree "%{buildroot}%{_prefix}"

%check
for file in %{buildroot}%{_datadir}/applications/*.desktop; do
    desktop-file-validate "$file"
done
appstreamcli validate --no-net %{buildroot}%{_metainfodir}/%{app_id}.metainfo.xml

%files
%license LICENSE
%dir %{_docdir}/%{name}
%doc %{_docdir}/%{name}/copyright
%license %{_docdir}/%{name}/THIRD_PARTY_NOTICES.txt.gz
%{_bindir}/frame-rust
%{_bindir}/frame-tools
# Not %%{_libdir}: the layout is the same as in the other packages (see common.sh).
%{_prefix}/lib/%{name}/
%{_datadir}/applications/%{app_id}.desktop
%{_datadir}/applications/io.github.frame_rust.Wallpaper.desktop
%{_metainfodir}/%{app_id}.metainfo.xml
%{_datadir}/icons/hicolor/*/apps/%{app_id}.png
# The desktops that own the parent directories need not be installed.
%dir %{_datadir}/gnome-shell
%dir %{_datadir}/gnome-shell/extensions
%{_datadir}/gnome-shell/extensions/%{ext_uuid}/
%dir %{_datadir}/plasma
%dir %{_datadir}/plasma/wallpapers
%{_datadir}/plasma/wallpapers/%{plasma_id}/

%changelog
* @DATE@ frame-rust contributors <noreply@frame-rust.invalid> - @VERSION@-1
- Release notes: https://github.com/aliumutidiz/frame-rust/releases
