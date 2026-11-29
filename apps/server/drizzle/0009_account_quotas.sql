CREATE TABLE "account_quota_minutes" (
	"provider" text NOT NULL,
	"account" text NOT NULL,
	"bucket_at" timestamp with time zone NOT NULL,
	"used_pct_max" real NOT NULL,
	CONSTRAINT "account_quota_minutes_provider_account_bucket_at_pk" PRIMARY KEY("provider","account","bucket_at")
);
--> statement-breakpoint
CREATE TABLE "account_quotas" (
	"provider" text NOT NULL,
	"account" text NOT NULL,
	"label" text,
	"plan" text,
	"used_pct" real,
	"resets_at" timestamp with time zone,
	"observed_at" timestamp with time zone,
	"source" text NOT NULL,
	"first_seen_at" timestamp with time zone DEFAULT now() NOT NULL,
	"last_seen_at" timestamp with time zone DEFAULT now() NOT NULL,
	CONSTRAINT "account_quotas_provider_account_pk" PRIMARY KEY("provider","account")
);
--> statement-breakpoint
CREATE TABLE "machine_accounts" (
	"machine_id" uuid NOT NULL,
	"provider" text NOT NULL,
	"account" text NOT NULL,
	"seen_at" timestamp with time zone NOT NULL,
	CONSTRAINT "machine_accounts_machine_id_provider_pk" PRIMARY KEY("machine_id","provider")
);
--> statement-breakpoint
ALTER TABLE "machine_accounts" ADD CONSTRAINT "machine_accounts_machine_id_machines_id_fk" FOREIGN KEY ("machine_id") REFERENCES "public"."machines"("id") ON DELETE cascade ON UPDATE no action;--> statement-breakpoint
CREATE INDEX "idx_account_quota_minutes_bucket_at" ON "account_quota_minutes" USING btree ("bucket_at");