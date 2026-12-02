# Makefile for Windows Precision Touchpad Rust drivers (mac-precision-touchpad).
#
# Common usage:
#   make help
#   make check                         # every Rust CI check (cargo xtask check), x64 and arm64
#   make test                          # host tests and host/KMDF Clippy only
#   make build                        # host arch, release
#   make build ARCH=all PROFILE=debug  # x64 + arm64, debug
#   make package ARCH=all              # unsigned release packages under target/package/<arch>/unsigned/
#   make sign                          # build, package, sign (auto-select cert), and verify
#   make sign ARCH=all DRIVER_VERSION=1.2.3.4
#   make sign SIGN_THUMBPRINT=<sha1> TIMESTAMP_URL=http://timestamp.digicert.com
#   make test-cert                     # create/export a local self-signed test cert
#   make trust-test-cert               # trust exported test cert (run as Administrator)
#   make ci ARCH=all

.NOTPARALLEL:

CARGO ?= cargo
PWSH ?= pwsh

SIGN_SCRIPT := tools/scripts/driver-sign.ps1

# Default ARCH matches `cargo xtask` (host architecture: x64 or arm64).
ifeq ($(PROCESSOR_ARCHITECTURE),ARM64)
DEFAULT_ARCH := arm64
else
DEFAULT_ARCH := x64
endif

ARCH ?= $(DEFAULT_ARCH)
PROFILE ?= release
DRIVER_VERSION ?=

# Signing options:
#   SIGN_ARGS          Raw `signtool sign` arguments (takes precedence if set)
#   SIGN_THUMBPRINT    Certificate SHA1 thumbprint in CurrentUser\My (/sha1)
#   SIGN_SUBJECT       Certificate subject name in CurrentUser\My (/n)
#   TIMESTAMP_URL      Optional RFC 3161 timestamp URL (/tr <url> /td sha256)
#   TEST_CERT_SUBJECT  Subject used by `make test-cert` / fallback in `make sign`
#   TEST_CERT_FILE     Exported .cer path for `make test-cert` / `make trust-test-cert`
SIGN_ARGS ?=
SIGN_THUMBPRINT ?=
SIGN_SUBJECT ?=
TIMESTAMP_URL ?=
TEST_CERT_SUBJECT ?= CN=AmtPtpDevice Test Sign
TEST_CERT_FILE ?= target/certs/AmtPtpDevice-TestSign.cer

# Prevent MSYS2/Git Bash from rewriting signtool slash options (e.g. /sha1, /fd).
export MSYS2_ARG_CONV_EXCL := *

ifeq ($(ARCH),all)
TARGET_ARCHES := x64 arm64
else ifeq ($(ARCH),x64)
TARGET_ARCHES := x64
else ifeq ($(ARCH),arm64)
TARGET_ARCHES := arm64
else
$(error Unsupported ARCH '$(ARCH)'. Expected: x64, arm64, or all)
endif

ifeq ($(PROFILE),release)
PROFILE_FLAG := --release
else ifeq ($(PROFILE),debug)
PROFILE_FLAG :=
else
$(error Unsupported PROFILE '$(PROFILE)'. Expected: release or debug)
endif

DRIVER_VERSION_FLAG := $(if $(strip $(DRIVER_VERSION)),--driver-version $(DRIVER_VERSION))
# `cargo xtask check` checks both architectures, as CI does, unless ARCH is given.
CHECK_ARCH_FLAG := $(if $(filter command line environment,$(origin ARCH)),--arch $(ARCH))
TIMESTAMP_ARGS := $(if $(strip $(TIMESTAMP_URL)),/tr $(TIMESTAMP_URL) /td sha256)

ifneq ($(strip $(SIGN_ARGS)),)
RESOLVED_SIGN_ARGS := $(SIGN_ARGS)
else ifneq ($(strip $(SIGN_THUMBPRINT)),)
RESOLVED_SIGN_ARGS := /sha1 $(SIGN_THUMBPRINT) $(TIMESTAMP_ARGS)
else ifneq ($(strip $(SIGN_SUBJECT)),)
RESOLVED_SIGN_ARGS := /n "$(SIGN_SUBJECT)" $(TIMESTAMP_ARGS)
else
RESOLVED_SIGN_ARGS :=
endif

SIGN_FLAG := $(if $(strip $(RESOLVED_SIGN_ARGS)),--sign $(RESOLVED_SIGN_ARGS))
# verify-package checks the package that `package` wrote: unsigned/ unless SIGN_* is set. `sign`
# always signs (with the test certificate when SIGN_* is unset), so it clears the flag.
VERIFY_PACKAGE_FLAG := $(if $(strip $(RESOLVED_SIGN_ARGS)),,-Unsigned)
PS_DRIVER_VERSION_ARG := $(if $(strip $(DRIVER_VERSION)),-DriverVersion "$(DRIVER_VERSION)")
PS_TIMESTAMP_ARG := $(if $(strip $(TIMESTAMP_URL)),-TimestampUrl "$(TIMESTAMP_URL)")

define NEWLINE


endef

.DEFAULT_GOAL := help

.PHONY: help build package package-sign sign test-cert trust-test-cert list-certs \
	verify-package verify-sign test test-host \
	fmt fmt-check check-line-length check-spi-deps check ci clean-package clean

help:
	@echo "Targets:"
	@echo "  build              Build KMDF drivers via cargo xtask build"
	@echo "  package            Build and assemble driver package(s) (unsigned unless SIGN_* set)"
	@echo "  sign               Build, package, sign (auto-select or create cert), and verify"
	@echo "  test-cert          Create or reuse a self-signed test cert and export .cer"
	@echo "  trust-test-cert    Install exported test cert to LocalMachine stores (Admin required)"
	@echo "  list-certs         List code-signing certificates in Windows certificate stores"
	@echo "  verify-package     Verify packaged SYS VERSIONINFO matches INF DriverVer"
	@echo "  verify-sign        Verify Authenticode signatures on packaged SYS and CAT files"
	@echo "  test               Run host tests and host/KMDF Clippy (cargo xtask check host drivers)"
	@echo "  test-host          Run host tests and host Clippy only (cargo xtask check host)"
	@echo "  fmt                Format Rust code in host and driver workspaces"
	@echo "  fmt-check          Check Rust formatting in host and driver workspaces"
	@echo "  check-line-length  Enforce the 600-line limit on Rust source files"
	@echo "  check-spi-deps     Verify MIT SPI driver does not depend on GPLv2 amtptp-usb-bt"
	@echo "  check              Run every Rust CI check (cargo xtask check)"
	@echo "  ci                 Run check, package, and verify-package"
	@echo "  clean-package      Remove packaged driver outputs and packaging build cache"
	@echo "  clean              Remove Cargo build artifacts and packaged outputs"
	@echo ""
	@echo "Variables:"
	@echo "  ARCH=$(ARCH)               Target architecture: x64 | arm64 | all (check, test: all unless set)"
	@echo "  PROFILE=$(PROFILE)        Build profile: release | debug"
	@echo "  DRIVER_VERSION=        Optional package version (a.b.c.d)"
	@echo "  SIGN_THUMBPRINT=       SHA1 thumbprint of certificate in CurrentUser\\My"
	@echo "  SIGN_SUBJECT=          Subject name of certificate in CurrentUser\\My"
	@echo "  TIMESTAMP_URL=         Optional RFC 3161 TSA URL (e.g. http://timestamp.digicert.com)"
	@echo "  SIGN_ARGS=             Raw signtool sign arguments (overrides SIGN_THUMBPRINT/SIGN_SUBJECT)"
	@echo "  TEST_CERT_SUBJECT=     Subject for test-cert (default: $(TEST_CERT_SUBJECT))"
	@echo "  TEST_CERT_FILE=        Exported .cer path (default: $(TEST_CERT_FILE))"

build:
	$(CARGO) xtask build --arch $(ARCH) $(PROFILE_FLAG)

package:
	$(CARGO) xtask package --arch $(ARCH) $(PROFILE_FLAG) $(DRIVER_VERSION_FLAG) $(SIGN_FLAG)

package-sign:
ifneq ($(strip $(RESOLVED_SIGN_ARGS)),)
	$(CARGO) xtask package --arch $(ARCH) $(PROFILE_FLAG) $(DRIVER_VERSION_FLAG) $(SIGN_FLAG)
else
	$(PWSH) -NoProfile -File $(SIGN_SCRIPT) -Action package -Arch $(ARCH) -BuildProfile $(PROFILE) -Cargo "$(CARGO)" $(PS_DRIVER_VERSION_ARG) $(PS_TIMESTAMP_ARG) -TestCertSubject "$(TEST_CERT_SUBJECT)" -TestCertFile "$(TEST_CERT_FILE)"
endif

sign: VERIFY_PACKAGE_FLAG :=
sign: package-sign verify-package verify-sign

test-cert:
	$(PWSH) -NoProfile -File $(SIGN_SCRIPT) -Action test-cert -TestCertSubject "$(TEST_CERT_SUBJECT)" -TestCertFile "$(TEST_CERT_FILE)"

trust-test-cert:
	$(PWSH) -NoProfile -File $(SIGN_SCRIPT) -Action trust-test-cert -TestCertFile "$(TEST_CERT_FILE)"

list-certs:
	$(PWSH) -NoProfile -File $(SIGN_SCRIPT) -Action list-certs

test:
	$(CARGO) xtask check host drivers $(CHECK_ARCH_FLAG)

test-host:
	$(CARGO) xtask check host

fmt:
	$(CARGO) fmt --all
	$(CARGO) fmt --manifest-path drivers/Cargo.toml --all

fmt-check:
	$(CARGO) xtask check fmt

check-line-length:
	$(CARGO) xtask check lines

check-spi-deps:
	$(CARGO) xtask check spi-deps $(CHECK_ARCH_FLAG)

verify-package:
	$(foreach arch,$(TARGET_ARCHES),$(PWSH) -NoProfile -File .github/scripts/rust-ci-package-version.ps1 -Arch $(arch) $(VERIFY_PACKAGE_FLAG)$(NEWLINE))

verify-sign:
	$(PWSH) -NoProfile -File $(SIGN_SCRIPT) -Action verify -Arch $(ARCH)

check:
	$(CARGO) xtask check $(CHECK_ARCH_FLAG)

ci: check package verify-package

clean-package:
	$(PWSH) -NoProfile -Command "Remove-Item -LiteralPath target/package, drivers/target/packaging -Recurse -Force -ErrorAction SilentlyContinue"

clean: clean-package
	$(CARGO) clean
	$(CARGO) clean --manifest-path drivers/Cargo.toml
