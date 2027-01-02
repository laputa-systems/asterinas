# SPDX-License-Identifier: MPL-2.0

EXTRA_C_FLAGS := -static -lpthread

ifneq ($(HOST_PLATFORM), x86_64-linux)
C_OBJS_FILTER += trace
endif

include ../../common/Makefile
