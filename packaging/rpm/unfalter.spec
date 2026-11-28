Name:           unfalter
Version:        0.2.0
Release:        1%{?dist}
Summary:        Local-first system longevity utility
License:        GPL-3.0-or-later
URL:            https://github.com/saketh1125/unfalter

ExclusiveArch:  x86_64

%description
Unfalter inspects current system volume and battery conditions, watches
foreground memory conditions, maintains opt-in local SQLite history, and
supports bounded manual CPU calibration without requiring elevated privileges.

%install
mkdir -p %{buildroot}%{_bindir}
mkdir -p %{buildroot}%{_docdir}/%{name}
install -m 0755 %{_sourcedir}/unfalter %{buildroot}%{_bindir}/unfalter
install -m 0644 %{_sourcedir}/README.md %{_sourcedir}/SECURITY.md %{buildroot}%{_docdir}/%{name}/
install -m 0644 %{_sourcedir}/docs/* %{buildroot}%{_docdir}/%{name}/

%files
%license LICENSE
%doc %{_docdir}/%{name}/README.md
%doc %{_docdir}/%{name}/SECURITY.md
%doc %{_docdir}/%{name}/*.md
%doc %{_docdir}/%{name}/*.html
%{_bindir}/unfalter
