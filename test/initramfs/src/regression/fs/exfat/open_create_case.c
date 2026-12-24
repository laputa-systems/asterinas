/* SPDX-License-Identifier: MPL-2.0 */

#include <errno.h>
#include <fcntl.h>
#include <unistd.h>

#include "../../common/test.h"

#define EXISTING_NAME "/exfat/ASTER_OPEN_CASE"
#define OTHER_CASE_NAME "/exfat/aster_open_case"

FN_SETUP(create_existing)
{
	CHECK(close(CHECK(open(EXISTING_NAME, O_CREAT | O_RDWR, 0644))));
}
END_SETUP()

FN_TEST(create_in_other_case_returns)
{
	int fd = open(OTHER_CASE_NAME, O_CREAT | O_RDWR, 0644);
	int error = errno;

	TEST_RES(fd, _ret >= 0 || error == EEXIST);
	if (fd >= 0)
		TEST_SUCC(close(fd));

	TEST_ERRNO(open(OTHER_CASE_NAME, O_CREAT | O_EXCL | O_RDWR, 0644),
		   EEXIST);
}
END_TEST()

FN_SETUP(cleanup)
{
	CHECK(unlink(EXISTING_NAME));
}
END_SETUP()
