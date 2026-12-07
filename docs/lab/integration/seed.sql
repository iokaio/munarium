-- SPDX-License-Identifier: Apache-2.0
-- Fictional records for the integration lab's disposable source database.
CREATE TABLE customers (
    id integer PRIMARY KEY,
    name text NOT NULL,
    region text NOT NULL
);

CREATE TABLE contracts (
    id integer PRIMARY KEY,
    customer_id integer NOT NULL REFERENCES customers(id),
    service text NOT NULL,
    effective_on date NOT NULL,
    expires_on date NOT NULL
);

CREATE TABLE support_tickets (
    id integer PRIMARY KEY,
    customer_id integer NOT NULL REFERENCES customers(id),
    topic text NOT NULL,
    resolution text NOT NULL
);

INSERT INTO customers VALUES
    (1, 'Alder Bakery', 'North'),
    (2, 'Bracken Books', 'West'),
    (3, 'Cedar Cycles', 'South'),
    (4, 'Dovetail Design', 'East'),
    (5, 'Elm Electric', 'North'),
    (6, 'Fern Florists', 'West'),
    (7, 'Grove Glass', 'South'),
    (8, 'Harbor Hardware', 'East');

INSERT INTO contracts VALUES
    (101, 1, 'Priority support', '2026-01-01', '2026-12-31'),
    (102, 2, 'Standard support', '2026-02-01', '2027-01-31'),
    (103, 3, 'Priority support', '2026-03-01', '2027-02-28'),
    (104, 4, 'Standard support', '2026-04-01', '2027-03-31'),
    (105, 5, 'Priority support', '2026-05-01', '2027-04-30'),
    (106, 6, 'Standard support', '2026-06-01', '2027-05-31'),
    (107, 7, 'Priority support', '2026-07-01', '2027-06-30'),
    (108, 8, 'Standard support', '2026-08-01', '2027-07-31');

INSERT INTO support_tickets VALUES
    (201, 1, 'Invoice copy', 'Sent a duplicate invoice.'),
    (202, 2, 'Account access', 'Reset the account password.'),
    (203, 3, 'Delivery address', 'Corrected the shipping address.'),
    (204, 4, 'Billing contact', 'Updated the billing contact.'),
    (205, 5, 'Order status', 'Confirmed the order had shipped.'),
    (206, 6, 'Receipt request', 'Sent a payment receipt.'),
    (207, 7, 'Service hours', 'Provided the support schedule.'),
    (208, 8, 'Contract copy', 'Sent the signed agreement.');
