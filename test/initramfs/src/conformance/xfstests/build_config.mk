# SPDX-License-Identifier: MPL-2.0

ifeq ($(ENABLE_CONFORMANCE_TEST), true)
ifeq ($(CONFORMANCE_TEST_SUITE):$(PJDFSTEST_FS_TYPE), pjdfstest:ext4)
include $(dir $(lastword $(MAKEFILE_LIST)))ext4/config/build_config.mk
else ifeq ($(CONFORMANCE_TEST_SUITE), xfstests)
include $(dir $(lastword $(MAKEFILE_LIST)))$(XFSTESTS_FS_TYPE)/config/build_config.mk
ifneq ($(XFSTESTS_FS_TYPE),ext4)
XFSTESTS_TEST_DEV ?= /dev/vdd
XFSTESTS_SCRATCH_DEV ?= /dev/vde
endif
endif
endif
