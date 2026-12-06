#!/usr/bin/env python3
"""Print the S3 credentials for a Cloudflare API token, as shell exports.

    eval "$(python3 tool/r2_credentials.py)"      # then `aws --endpoint-url ... s3 cp`

R2's S3 API wants an access key pair, and Cloudflare defines one for any API
token: the access key id is the token's own id (read from the token-verify
endpoint) and the secret access key is the SHA-256 of the token value. So the
project keeps one secret, `R2_ADMIN_TOKEN`, and no key pair that has to be
created, scoped and rotated beside it.

    R2_ACCOUNT_ID    the Cloudflare account id
    R2_ADMIN_TOKEN   a Cloudflare API token with R2 write access

The same derivation lives in tool/publish_updates.py for the repositories that
publish with it. Standard library only; nothing is printed but the exports, and
the token itself is never printed.

Exit codes: 0 done, 1 the token could not be verified, 2 configuration.
"""

from __future__ import annotations

import hashlib
import json
import os
import sys
import urllib.error
import urllib.request

API = "https://api.cloudflare.com/client/v4"


def derive(account_id: str, token: str, api_base: str = API) -> tuple[str, str]:
    secret = hashlib.sha256(token.encode()).hexdigest()
    errors = []
    for path in (f"/accounts/{account_id}/tokens/verify", "/user/tokens/verify"):
        request = urllib.request.Request(
            api_base.rstrip("/") + path,
            headers={"Authorization": f"Bearer {token}", "Accept": "application/json"},
        )
        try:
            with urllib.request.urlopen(request, timeout=60) as response:
                body = json.loads(response.read())
        except urllib.error.HTTPError as error:
            errors.append(f"{path}: HTTP {error.code}")
            continue
        except (urllib.error.URLError, json.JSONDecodeError) as error:
            errors.append(f"{path}: {error}")
            continue
        result = body.get("result") or {}
        if body.get("success") and result.get("id") and result.get("status", "active") == "active":
            return str(result["id"]), secret
        errors.append(f"{path}: token is not active")
    raise SystemExit(
        "r2_credentials: R2_ADMIN_TOKEN could not be verified with Cloudflare ("
        + "; ".join(errors)
        + "). Check that the token is valid and that R2_ACCOUNT_ID owns it."
    )


def self_test() -> None:
    import io
    import unittest.mock

    class Reply(io.BytesIO):
        def __enter__(self):
            return self

        def __exit__(self, *_):
            return False

    def answer(payload):
        return lambda request, timeout=0: Reply(json.dumps(payload).encode())

    with unittest.mock.patch("urllib.request.urlopen", answer({"success": True, "result": {"id": "tok", "status": "active"}})):
        key, secret = derive("acct", "t", "https://api.invalid")
    assert key == "tok", key
    assert secret == hashlib.sha256(b"t").hexdigest(), secret
    with unittest.mock.patch("urllib.request.urlopen", answer({"success": True, "result": {"id": "tok", "status": "disabled"}})):
        try:
            derive("acct", "t", "https://api.invalid")
        except SystemExit:
            pass
        else:
            raise AssertionError("an inactive token must be refused")
    print("r2_credentials: self-test ok")


def main(argv: list[str]) -> int:
    if argv == ["--self-test"]:
        self_test()
        return 0
    account_id = os.environ.get("R2_ACCOUNT_ID", "").strip()
    token = os.environ.get("R2_ADMIN_TOKEN", "").strip()
    missing = [n for n, v in (("R2_ACCOUNT_ID", account_id), ("R2_ADMIN_TOKEN", token)) if not v]
    if missing:
        sys.stderr.write("r2_credentials: set " + " and ".join(missing) + " in the CircleCI project environment variables.\n")
        return 2
    key, secret = derive(account_id, token, os.environ.get("CLOUDFLARE_API_BASE", "").strip() or API)
    print(f"export AWS_ACCESS_KEY_ID='{key}'")
    print(f"export AWS_SECRET_ACCESS_KEY='{secret}'")
    print("export AWS_DEFAULT_REGION='auto'")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
