# SPDX-License-Identifier: Apache-2.0
"""Change one fictional item in a disposable DynamoDB Local fixture."""

import argparse

from seed import call, local_endpoint


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--endpoint", required=True)
    args = parser.parse_args()
    try:
        endpoint = local_endpoint(args.endpoint)
    except ValueError as error:
        parser.error(str(error))
    call(endpoint, "DynamoDB_20120810.PutItem", {"TableName": "Inventory", "Item": {
        "id": {"S": "customer-1"}, "version": {"N": "2"},
        "amount": {"N": "250"}, "effective_at": {"S": "2026-01-15"},
    }})
    print("Changed the second fictional balance entry to 250.")


if __name__ == "__main__":
    main()
