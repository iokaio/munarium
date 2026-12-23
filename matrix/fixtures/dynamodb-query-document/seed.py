# SPDX-License-Identifier: Apache-2.0
"""Create fictional data in a disposable, loopback-only DynamoDB Local."""

import argparse
import datetime
import hashlib
import hmac
import json
import sys
import time
import urllib.error
import urllib.parse
import urllib.request


def sign(key, text):
    return hmac.new(key, text.encode("utf-8"), hashlib.sha256).digest()


def call(endpoint, target, payload):
    parsed = urllib.parse.urlsplit(endpoint)
    body = json.dumps(payload, separators=(",", ":")).encode("utf-8")
    now = datetime.datetime.now(datetime.timezone.utc)
    timestamp = now.strftime("%Y%m%dT%H%M%SZ")
    date = timestamp[:8]
    content_type = "application/x-amz-json-1.0"
    headers = (
        f"content-type:{content_type}\n"
        f"host:{parsed.netloc}\n"
        f"x-amz-date:{timestamp}\n"
        f"x-amz-target:{target}\n"
    )
    signed_headers = "content-type;host;x-amz-date;x-amz-target"
    body_hash = hashlib.sha256(body).hexdigest()
    canonical = f"POST\n/\n\n{headers}\n{signed_headers}\n{body_hash}"
    scope = f"{date}/us-east-1/dynamodb/aws4_request"
    text = f"AWS4-HMAC-SHA256\n{timestamp}\n{scope}\n{hashlib.sha256(canonical.encode()).hexdigest()}"
    key = sign(sign(sign(sign(b"AWS4local-emulator-only", date), "us-east-1"), "dynamodb"), "aws4_request")
    signature = hmac.new(key, text.encode("utf-8"), hashlib.sha256).hexdigest()
    authorization = f"AWS4-HMAC-SHA256 Credential=FictionalLocalKey/{scope}, SignedHeaders={signed_headers}, Signature={signature}"
    request = urllib.request.Request(endpoint, data=body, method="POST", headers={
        "Content-Type": content_type, "Host": parsed.netloc,
        "X-Amz-Date": timestamp, "X-Amz-Target": target, "Authorization": authorization,
    })
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    with opener.open(request, timeout=3) as response:
        return json.load(response)


def local_endpoint(raw):
    parsed = urllib.parse.urlsplit(raw)
    if (not raw.startswith("http://127.0.0.1:") or parsed.scheme != "http"
            or parsed.hostname != "127.0.0.1" or parsed.port is None or parsed.path not in ("", "/")
            or parsed.query or parsed.fragment or parsed.username or parsed.password):
        raise ValueError("endpoint must be a literal 127.0.0.1 HTTP origin with a port")
    return f"http://127.0.0.1:{parsed.port}/"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--endpoint", default="http://127.0.0.1:18085/")
    args = parser.parse_args()
    try:
        endpoint = local_endpoint(args.endpoint)
    except ValueError as error:
        parser.error(str(error))
    create = {
        "TableName": "Inventory", "BillingMode": "PAY_PER_REQUEST",
        "AttributeDefinitions": [{"AttributeName": "id", "AttributeType": "S"}, {"AttributeName": "version", "AttributeType": "N"}],
        "KeySchema": [{"AttributeName": "id", "KeyType": "HASH"}, {"AttributeName": "version", "KeyType": "RANGE"}],
    }
    for attempt in range(120):
        try:
            call(endpoint, "DynamoDB_20120810.CreateTable", create)
            break
        except urllib.error.HTTPError as error:
            if error.code < 500 or attempt == 119:
                raise RuntimeError(f"could not create fixture table (HTTP {error.code}); use an empty emulator") from None
        except (urllib.error.URLError, OSError):
            if attempt == 119:
                raise RuntimeError("DynamoDB Local did not become ready") from None
        time.sleep(0.25)
    for version, amount in ((1, 100), (2, 200)):
        call(endpoint, "DynamoDB_20120810.PutItem", {"TableName": "Inventory", "Item": {
            "id": {"S": "customer-1"}, "version": {"N": str(version)},
            "amount": {"N": str(amount)}, "effective_at": {"S": "2026-01-15"},
        }})
    print("Created Inventory with two fictional balance entries.")


if __name__ == "__main__":
    try:
        main()
    except (RuntimeError, urllib.error.URLError, OSError) as error:
        print(str(error), file=sys.stderr)
        sys.exit(1)
