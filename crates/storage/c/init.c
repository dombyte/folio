/* SPDX-FileCopyrightText: 2026 dombyte */
/* SPDX-License-Identifier: Apache-2.0 */
#include "sqlite3.h"

int sqlite3_register_cksumvfs(const char *);

/* Every new connection asks for 8 reserved bytes per page: a new database then gets checksums. */
static int reserve(sqlite3 *db, char **err, const struct sqlite3_api_routines *api) {
  int n = 8;
  (void)err;
  (void)api;
  sqlite3_file_control(db, "main", SQLITE_FCNTL_RESERVE_BYTES, &n);
  return SQLITE_OK;
}

/* SQLITE_EXTRA_INIT hook (.cargo/config.toml): runs once inside sqlite3_initialize(), but outside
 * its lock. storage's `db::connect` therefore finishes it before any database is opened. */
int folio_cksum_init(const char *unused) {
  int rc = sqlite3_register_cksumvfs(unused);
  if (rc == SQLITE_OK) rc = sqlite3_auto_extension((void (*)(void))reserve);
  return rc;
}
