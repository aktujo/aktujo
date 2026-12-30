---
title: What is planned
nav_order: 7
---

# What is planned

What aktujo can do today is in this documentation and, release by release, in the
[changelog](https://github.com/aktujo/aktujo/blob/main/CHANGELOG.md). Why aktujo exists and what it wants to become is in
the [whitepaper](https://github.com/aktujo/whitepaper). Between the two lies this list. It has no dates, and its order is
not a promise. Before version 1.0 the format of the data may still change.

| Part | What is meant |
|---|---|
| **Apps** | for computers and phones, with the camera; in work in [aktujo/apps](https://github.com/aktujo/apps). First with a relay, then also at a server. |
| **Workflows and signatures** | checking the signatures of documents that arrive, chains of approvals across people, signing, then qualified signatures through those who may issue them: [RFC 0010](rfc/0010-signatures.md). aktujo does not become a trust service provider itself. |
| **The log as a report** | the audit log of a document, exported together with it. |
| **Direct sync** | between one's own devices, without a relay. OPEN: the transport, and how to reach devices behind NAT. |
| **High availability** | several processes side by side, and an operator for Kubernetes that installs, updates and scales aktujo. |
| **Import** | from other programs. OPEN: from which, and when. |

An independent review of the cryptography is still to be done (OPEN).
