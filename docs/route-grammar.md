# Reading the proposed route tree

Design for M7. The code below sketches the proposed `routes!` input. Today the examples use `Scope`, typed endpoints, `RouteSet` and ordinary functions. The [proof types](dependency-checks.md#authorization-proofs) are available today.

Read each leaf with its nearest scope. The path, credential, access rule, format and exceptional policies should fit on one screen. Inspect the action for the business decision and the function for its inputs and effects.

## Dispatch

```rust
routes! {
    auth DispatchAuth;

    Html {
        GET  "login"  Public => login_page;
        POST "login"  Public guest_csrf pre_auth(login_limit) => login_submit;
        POST "logout" Session => logout;
    }

    Html "tenants/{tenant_id:TenantId}/shipments" {
        Session tenant(tenant_id) {
            GET  "" => shipments_index;
            POST "" [tenant CreateShipmentAction] => shipment_create_form;
        }
        GET "{shipment_id:ShipmentId}/label" Signed("shipments.label") => shipment_label;
    }

    Json "api/v1/tenants/{tenant_id:TenantId}" Bearer tenant(tenant_id) {
        GET "analytics" [tenant ReadAnalyticsAction] => list_analytics;

        POST "shipments" [tenant CreateShipmentAction] => api_create_shipment {
            idempotent;
            body_limit(32 * 1024);
            cors(portal_cors);
            limit(shipment_limits);
        }

        POST "invoices/{invoice_id:InvoiceId}/refunds" [ApproveRefund] => queue_refund {
            idempotent(BillingRefundScope, replay = RefundAccess);
            cors(portal_cors);
        }
    }

    Json {
        POST "webhooks/payments" Webhook(PaymentGateway::webhook_verifier) => payment_webhook;
    }
}
```

The [shipping paths](../examples/dispatch/src/shipping/routes.rs) and [API paths](../examples/dispatch/src/routes.rs) use different credentials. A signed label is a sibling of the session group. The webhook verifies the original body and uses its verified replay key. It has no bearer requirement or client-supplied idempotency key.

`tenant(tenant_id)` binds membership to a capture. `[tenant CreateShipmentAction]` requests permission for the collection. This distinction matters because [the same action](../examples/dispatch/src/auth.rs) also checks individual shipments. After insertion the application must obtain the record proof before calling `enqueue_label`. The route cannot authorize a row that does not exist yet.

## Backroom

```rust
routes! {
    auth BackroomAuth;

    Html {
        GET  ""              Session optional => home;
        GET  "login"         Public => login_page;
        POST "login"         Public guest_csrf pre_auth(login_limit) => login;
        POST "signup"        Public guest_csrf pre_auth(signup_limit) => signup;
        POST "session/reset" Public csrf_exempt => session_reset;
        POST "logout"        Session => logout;
    }

    Html "orgs/{org_id:OrgId}/orders" {
        Session tenant(org_id) {
            GET  ""                        => orders_index;
            GET  "{order_id:OrderId}"       => order_show;
            POST "{order_id:OrderId}/refund" [RefundOrder] => order_refund_form;
        }
        GET "{order_id:OrderId}/receipt" Signed("orders.receipt") => order_receipt;
    }

    Json "api/v1/orgs/{org_id:OrgId}" Bearer tenant(org_id) {
        POST "orders/{order_id:OrderId}/refunds" [RefundOrder] => api_refund_json {
            body_limit(16 * 1024);
            idempotent(replay = RefundAccess);
        }
    }
}
```

The [order page](../examples/backroom/src/handlers.rs) uses membership to grant admission. Its `can(RefundOrder, &order)` call controls whether to render the refund form. The POST requires its own live authorization. The form redirects after commit. The JSON adapter returns a receipt. Both call `apply_refund` with the exact same proof type.

These sketches omit health routes and show the orders subtree at one mount. Keep ordinary Rust mounting for reusable trees. Backroom's [legacy mount](../examples/backroom/src/routes.rs) must reuse the subtree with distinct route IDs, typed URLs and the separate `legacy_orders.receipt` signing name. A function rename must never silently change a signature name, rate bucket or receipt scope.

## Rules for expansion

- **Paths.** One string per meaningful scope or leaf, relative to its parent. The empty string means the scope itself. Parse capture types as Rust paths, emit real Rust type references, and reuse each capture for typed URLs and extraction. Reject duplicate names and references to unknown captures. Keep the existing single-capture tenant prefix. Do not select one of several matching record IDs by position.
- **Admission.** Require one effective format and one access policy per leaf. A child can add an action but cannot silently replace an inherited guard or remove a tenant requirement. Put exceptions beside the protected group. `Session` and `Bearer` require authentication. `Session optional` allows a guest and reads an existing identity. `Public` skips credentials. Require one explicit CSRF choice on guest HTML writes. Preserve automatic session CSRF checks.
- **Format.** `Html` and `Json` choose response and error behavior, independently of the guard, method and body extractor. Keep validation, redirects, flash, success status and view rendering in Rust. A JSON webhook needs the raw signed body.
- **Actions.** Bind the backend once for the tree. `[A]` supplies `Proof<'_, A>` and `[tenant A]` supplies `TenantProof<'_, A>`. Call the function directly so compiler errors point at its parameter. Keep these as ordinary Rust paths, including associated functions using `Self`. Safe methods must reject write actions. A route without an action can still require membership.
- **Writes and retries.** For conventional writes the adapter owns the transaction and lends it to the operation. For idempotent requests bind actor, tenant, target and validated payload. Check current replay authority before reading a receipt. On a miss, reload the target inside the savepoint and require the operation's proof. Commit the receipt and effects together. Default replay to the same action unless an explicit replay policy is supplied. Require matching backend and target. Keep invoice amount checks and order version checks in Rust.
- **Boundaries.** Express limits and CORS as references to ordinary Rust policies. Preserve the existing checked builder and modifier requirements. Leave custom lookup, transaction orchestration and response adaptation available in handwritten bindings. A custom binding must not advertise an action that the generated call does not enforce.

## Before replacing a handwritten route

Compare the generated and existing route inventories, typed links, error formats, status codes, signed URL isolation and middleware behavior. Compile incorrect action, backend, target, capture and read/write combinations. Exercise both refund paths, replay after a state change, membership changes and failure after a write. In the editor, check navigation and rename for action and handler paths separately from the types embedded in path strings. The latter is the main tooling trade-off of this spelling.
