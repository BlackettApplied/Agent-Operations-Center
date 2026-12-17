CREATE TABLE "collector_logins" (
	"provider" text NOT NULL,
	"account" text NOT NULL,
	"pool" text DEFAULT '' NOT NULL,
	"collector_id" uuid NOT NULL,
	"collector_since" timestamp with time zone NOT NULL,
	"collected_at" timestamp with time zone,
	"login_expires_at" timestamp with time zone,
	"signed_out" boolean DEFAULT false NOT NULL,
	CONSTRAINT "collector_logins_collector_id_provider_account_pool_pk" PRIMARY KEY("collector_id","provider","account","pool")
);
--> statement-breakpoint
ALTER TABLE "account_quotas" DROP CONSTRAINT "account_quotas_collector_id_machines_id_fk";
--> statement-breakpoint
ALTER TABLE "collector_logins" ADD CONSTRAINT "collector_logins_collector_id_machines_id_fk" FOREIGN KEY ("collector_id") REFERENCES "public"."machines"("id") ON DELETE cascade ON UPDATE no action;--> statement-breakpoint
INSERT INTO "collector_logins" (provider, account, pool, collector_id, collector_since, collected_at, login_expires_at, signed_out)
SELECT provider, account, pool, collector_id, COALESCE(collector_since, last_seen_at), collected_at, login_expires_at, signed_out
FROM "account_quotas" WHERE collector_id IS NOT NULL;
--> statement-breakpoint
ALTER TABLE "account_quotas" DROP COLUMN "collector_id";--> statement-breakpoint
ALTER TABLE "account_quotas" DROP COLUMN "collector_since";--> statement-breakpoint
ALTER TABLE "account_quotas" DROP COLUMN "collected_at";--> statement-breakpoint
ALTER TABLE "account_quotas" DROP COLUMN "login_expires_at";--> statement-breakpoint
ALTER TABLE "account_quotas" DROP COLUMN "signed_out";