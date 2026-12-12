// SPDX-License-Identifier: MPL-2.0

#include <errno.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>

#define MIB (1024 * 1024)

int main(int argc, char **argv)
{
	static unsigned char block[MIB];
	uint64_t state = 0;
	char *end;
	unsigned long long count;

	if (argc != 2) {
		fprintf(stderr, "usage: boot-pad MIB\n");
		return 2;
	}
	errno = 0;
	count = strtoull(argv[1], &end, 10);
	if (errno != 0 || end == argv[1] || *end != '\0') {
		fprintf(stderr, "boot-pad: not a size in MiB: %s\n", argv[1]);
		return 2;
	}
	for (unsigned long long n = 0; n < count; n++) {
		for (size_t i = 0; i < MIB; i += 8) {
			uint64_t z = state += 0x9e3779b97f4a7c15ULL;

			z = (z ^ (z >> 30)) * 0xbf58476d1ce4e5b9ULL;
			z = (z ^ (z >> 27)) * 0x94d049bb133111ebULL;
			z ^= z >> 31;
			for (int b = 0; b < 8; b++)
				block[i + b] = (unsigned char)(z >> (8 * b));
		}
		if (fwrite(block, 1, MIB, stdout) != MIB) {
			perror("boot-pad");
			return 1;
		}
	}
	if (fflush(stdout) != 0) {
		perror("boot-pad");
		return 1;
	}
	return 0;
}
