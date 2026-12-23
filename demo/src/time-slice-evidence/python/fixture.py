# SPDX-License-Identifier: Apache-2.0
"""Mutate only the disposable fixture sources between captures."""

import csv
import os
import sys
from pathlib import Path

import boto3
import psycopg2

FIXTURES = Path("/fixtures")


def stage_postgres(revision: str) -> None:
    if revision not in {"second", "changed"}:
        raise ValueError("Unknown PostgreSQL fixture revision")
    with (
        psycopg2.connect(
            host="source-db",
            user="source_admin",
            dbname="orders",
            password=os.environ["DEMO_SOURCE_DB_PASSWORD"],
            connect_timeout=5,
        ) as connection,
        connection.cursor() as cursor,
    ):
        cursor.execute(
            (FIXTURES / "postgres" / f"{revision}.sql").read_text(encoding="utf-8")
        )


def stage_dynamo(revision: str) -> None:
    if revision not in {"initial", "second"}:
        raise ValueError("Unknown DynamoDB fixture revision")
    token = os.environ["DEMO_MATRIX_RW"]
    client = boto3.client(
        "dynamodb",
        endpoint_url="https://tls-bridge:8000",
        verify="/trust/ca.crt",
        region_name="us-east-1",
        aws_access_key_id=token,
        aws_secret_access_key=token,
    )
    if revision == "initial":
        client.create_table(
            TableName="WorkshopStock",
            AttributeDefinitions=[
                {"AttributeName": "id", "AttributeType": "S"},
                {"AttributeName": "revision", "AttributeType": "N"},
            ],
            KeySchema=[
                {"AttributeName": "id", "KeyType": "HASH"},
                {"AttributeName": "revision", "KeyType": "RANGE"},
            ],
            BillingMode="PAY_PER_REQUEST",
        )
        client.get_waiter("table_exists").wait(
            TableName="WorkshopStock", WaiterConfig={"Delay": 1, "MaxAttempts": 30}
        )
    with (FIXTURES / "dynamo" / f"{revision}.csv").open(
        encoding="utf-8", newline=""
    ) as file:
        for row in csv.DictReader(line for line in file if not line.startswith("#")):
            client.put_item(
                TableName="WorkshopStock",
                Item={
                    "id": {"S": row["id"]},
                    "revision": {"N": row["revision"]},
                    "units": {"N": row["units"]},
                    "recorded_on": {"S": row["recorded_on"]},
                },
                ConditionExpression="attribute_not_exists(#id)",
                ExpressionAttributeNames={"#id": "id"},
            )


if __name__ == "__main__":
    source, revision = sys.argv[1:]
    {"postgres": stage_postgres, "dynamo": stage_dynamo}[source](revision)
