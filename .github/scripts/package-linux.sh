#!/usr/bin/env bash
set -euo pipefail

binary=$1
version=$2
output=$3

deb_arch=$(dpkg --print-architecture)
rpm_arch=$(uname -m)
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT

deb_dir=$work/deb
mkdir -p "$deb_dir/DEBIAN" "$output"
install -Dm755 "$binary" "$deb_dir/usr/bin/kshift"
mkdir -p "$deb_dir/usr/share/doc/kshift"
{
  printf 'License: MIT OR Apache-2.0\n\n'
  cat LICENSE LICENSE-APACHE
} > "$deb_dir/usr/share/doc/kshift/copyright"
cat > "$deb_dir/DEBIAN/control" <<EOF
Package: kshift
Version: $version-1
Architecture: $deb_arch
Maintainer: kshift maintainers <${GITHUB_REPOSITORY_OWNER_ID}+${GITHUB_REPOSITORY_OWNER}@users.noreply.github.com>
Section: utils
Priority: optional
Depends: libc6 (>= 2.39), libgcc-s1
Description: Manage local Kubernetes contexts
EOF
dpkg-deb --root-owner-group --build "$deb_dir" "$output/kshift_${version}-1_${deb_arch}.deb"

rpm_dir=$work/rpm
install -Dm755 "$binary" "$rpm_dir/SOURCES/kshift"
install -m 644 LICENSE LICENSE-APACHE "$rpm_dir/SOURCES/"
cat > "$work/kshift.spec" <<EOF
Name: kshift
Version: $version
Release: 1
Summary: Manage local Kubernetes contexts
License: MIT OR Apache-2.0
Source0: kshift
Source1: LICENSE
Source2: LICENSE-APACHE

%description
Manage local Kubernetes contexts.

%install
install -Dm755 "%{SOURCE0}" "%{buildroot}%{_bindir}/kshift"
install -Dm644 "%{SOURCE1}" "%{buildroot}%{_datadir}/licenses/kshift/LICENSE"
install -Dm644 "%{SOURCE2}" "%{buildroot}%{_datadir}/licenses/kshift/LICENSE-APACHE"

%files
%{_bindir}/kshift
%license %{_datadir}/licenses/kshift/LICENSE
%license %{_datadir}/licenses/kshift/LICENSE-APACHE
EOF
# Keep the prebuilt binary intact and let RPM generate its ELF dependencies.
rpmbuild -bb --target "$rpm_arch" --define "_topdir $rpm_dir" \
  --define '__os_install_post %{nil}' "$work/kshift.spec"
cp "$rpm_dir/RPMS/$rpm_arch/kshift-$version-1.$rpm_arch.rpm" "$output/"
