# Optimized AWS profile

`infra/optimized` is an independent low-cost Indus deployment profile. The
existing `infra/terraform` tree remains the **main** profile and is not read,
renamed, or modified by this tree.

Optimized has a separate Terraform bootstrap, backend, IAM roles, ECR
repositories, VPC, EC2 host, standard RDS PostgreSQL database, S3 artifact
bucket, Cognito pool, secrets, and deployment workflow. It never uses a
Terraform remote-state reference to main.

The runtime is deliberately single-host and single-AZ: one `t3a.small`
EC2 host, local persistent Valkey, and one `db.t4g.micro`
RDS instance. The database subnet group includes a second empty
subnet in a second AZ because RDS requires it; it does not create a standby.
There is no EKS, Aurora, RDS Proxy, MSK, ElastiCache, ALB, CloudFront, or NAT
gateway.

The host has 2 GiB of memory for the complete multi-process container set. From
November 28 to December 27, 2026, the 4 GiB host used at most 1.25 GiB in its
10-minute `sar` readings, including report runs and releases. Move back to
`t3a.medium` if a process is OOM killed or Sidekiq stops draining its queue.

The host retains an Elastic IP because the production apex record points
directly to it. There is no separate `optimized.tryindus.ca` hosted zone or
endpoint. If branded Cognito email is enabled later, supply the existing
`tryindus.ca` hosted-zone ID through `branded_email_zone_id`; do not create a
second hosted zone.

Bootstrap and environment state are stored in the bucket that bootstrap creates.
Configure each from its `backend.hcl.example` and run `terraform init
-backend-config=backend.hcl`. A new account has no bucket yet, so create an
ignored `backend_override.tf` in `bootstrap` containing
`terraform { backend "local" {} }`, apply, delete the override, and run
`terraform init -migrate-state -backend-config=backend.hcl`. Keep all real
backend and variable files ignored.

See [the optimized AWS runbook](./RUNBOOK.md) for
provisioning, release, recovery, and cost details.
Use the [cost worksheet](COSTS.md) with current regional pricing and measured
usage when reviewing spend.
