ALTER TABLE "account_quota_minutes" ADD COLUMN "pool" text DEFAULT '' NOT NULL;--> statement-breakpoint
ALTER TABLE "account_quotas" ADD COLUMN "pool" text DEFAULT '' NOT NULL;--> statement-breakpoint
ALTER TABLE "machine_accounts" ADD COLUMN "pool" text DEFAULT '' NOT NULL;--> statement-breakpoint
ALTER TABLE "account_quota_minutes" DROP CONSTRAINT "account_quota_minutes_provider_account_bucket_at_pk";--> statement-breakpoint
ALTER TABLE "account_quotas" DROP CONSTRAINT "account_quotas_provider_account_pk";--> statement-breakpoint
ALTER TABLE "machine_accounts" DROP CONSTRAINT "machine_accounts_machine_id_provider_pk";--> statement-breakpoint
ALTER TABLE "account_quota_minutes" ADD CONSTRAINT "account_quota_minutes_provider_account_pool_bucket_at_pk" PRIMARY KEY("provider","account","pool","bucket_at");--> statement-breakpoint
ALTER TABLE "account_quotas" ADD CONSTRAINT "account_quotas_provider_account_pool_pk" PRIMARY KEY("provider","account","pool");--> statement-breakpoint
ALTER TABLE "machine_accounts" ADD CONSTRAINT "machine_accounts_machine_id_provider_pool_pk" PRIMARY KEY("machine_id","provider","pool");