# SPDX-License-Identifier: GPL-2.0-only

ftlproxy_root := $(abspath $(dir $(lastword $(MAKEFILE_LIST)))/..)

ftlproxy_crates := $(FTLPROXY_CRATES)

ftlproxy-crate-objs := ftlproxy_zerocopy.o $(addsuffix .o,$(ftlproxy_crates))
ftlproxy-crate-targets := $(addprefix $(obj)/,$(ftlproxy-crate-objs))
ftlproxy_crate_search := -L$(obj) -L$(FTLPROXY_ZEROCOPY_DERIVE)

ftlproxy_extern = --extern $(if $(filter ftlproxy_zerocopy,$(1)),zerocopy,$(1))=$(obj)/lib$(1).rlib

ftlproxy-crate-externs := $(foreach crate,$(ftlproxy_crates),$(call ftlproxy_extern,$(crate))) \
	$(ftlproxy_crate_search)

ftlproxy-vendor-free-externs := $(foreach crate,$(filter-out $(FTLPROXY_VENDOR_CRATES),$(ftlproxy_crates)),\
	$(call ftlproxy_extern,$(crate))) $(ftlproxy_crate_search)

ftlproxy_crate_rustflags = $(filter-out --edition=%,$(rust_flags)) \
	-Zunstable-options --sysroot=/dev/null -L$(objtree)/rust $(ftlproxy_crate_search) --crate-type rlib

ftlproxy_crate = $(basename $(notdir $@))

ftlproxy_without_float_formatting := --cfg no_fp_fmt_parse

# Without --out-dir, rustc writes temporary files into the working directory, which is read-only in
# the Nix store under Linux 6.12. The Rust rule of kbuild passes --out-dir for the same reason
# (scripts/Makefile.build of Linux 6.12.118, checked on 2026-11-26).
quiet_cmd_ftlproxy_crate = $(if $(ftlproxy_skip_clippy),RUSTC,$(RUSTC_OR_CLIPPY_QUIET)) L $@
      cmd_ftlproxy_crate = $(ftlproxy_crate_env) $(if $(ftlproxy_skip_clippy),$(RUSTC),$(RUSTC_OR_CLIPPY)) \
	$(ftlproxy_crate_rustflags) $(ftlproxy_crate_flags) \
	--crate-name $(ftlproxy_crate) \
	--out-dir $(dir $@) \
	--emit=obj=$@ \
	--emit=link=$(obj)/lib$(ftlproxy_crate).rlib \
	--emit=metadata=$(obj)/lib$(ftlproxy_crate).rmeta \
	$< $(cmd_objtool)

# kbuild compiles the crates that it vendors with --cap-lints=allow and without clippy (skip_clippy
# in rust/Makefile of Linux 7.3.5, checked on 2026-11-28); zerocopy comes from crates.io the same way.
$(obj)/ftlproxy_zerocopy.o: private ftlproxy_skip_clippy = 1
$(obj)/ftlproxy_zerocopy.o: private ftlproxy_crate_env = CARGO_PKG_VERSION=$(FTLPROXY_ZEROCOPY_VERSION)
$(obj)/ftlproxy_zerocopy.o: private ftlproxy_crate_flags = --edition=2021 --cap-lints=allow \
	--cfg 'feature="derive"' $(ftlproxy_without_float_formatting) \
	--extern zerocopy_derive=$(FTLPROXY_ZEROCOPY_DERIVE)/libzerocopy_derive.so
$(obj)/ftlproxy_zerocopy.o: $(FTLPROXY_ZEROCOPY_SRC)/src/lib.rs FORCE
	$(call if_changed,ftlproxy_crate)

ftlproxy_rust_files = $(filter %.rs,$(wildcard $(1)/*)) \
	$(foreach subdirectory,$(wildcard $(1)/*/),$(call ftlproxy_rust_files,$(patsubst %/,%,$(subdirectory))))

define ftlproxy_workspace_crate
$$(obj)/$(1).o: private ftlproxy_crate_flags = --edition=2024 --cfg ftlproxy_kbuild \
	$$(foreach dep,$$(FTLPROXY_DEPS_$(1)),$$(call ftlproxy_extern,$$(dep)))
$$(obj)/$(1).o: $(ftlproxy_root)/crates/$(subst _,-,$(1))/src/lib.rs \
	$(call ftlproxy_rust_files,$(ftlproxy_root)/crates/$(subst _,-,$(1))/src) \
	$(addprefix $$(obj)/,$(addsuffix .o,$(FTLPROXY_DEPS_$(1)))) FORCE
	$$(call if_changed,ftlproxy_crate)
endef
$(foreach crate,$(ftlproxy_crates),$(eval $(call ftlproxy_workspace_crate,$(crate))))

$(obj)/ftlproxy_vendors.o: $(FTLPROXY_VENDORS_GEN)/registrations.rs

targets += $(ftlproxy-crate-objs)
clean-files += $(foreach crate,$(basename $(ftlproxy-crate-objs)),lib$(crate).rlib lib$(crate).rmeta)
