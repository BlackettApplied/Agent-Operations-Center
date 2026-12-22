CREATE TABLE "quota_decisions" (
	"provider" text NOT NULL,
	"changed_at" timestamp with time zone NOT NULL,
	"from_account" text,
	"to_account" text NOT NULL,
	"reason" text NOT NULL,
	"figures" jsonb NOT NULL,
	CONSTRAINT "quota_decisions_provider_changed_at_pk" PRIMARY KEY("provider","changed_at")
);
--> statement-breakpoint
CREATE TABLE "quota_samples" (
	"provider" text NOT NULL,
	"account" text NOT NULL,
	"role" text NOT NULL,
	"observed_at" timestamp with time zone NOT NULL,
	"figure" jsonb NOT NULL,
	CONSTRAINT "quota_samples_provider_observed_at_account_role_pk" PRIMARY KEY("provider","observed_at","account","role")
);
--> statement-breakpoint
ALTER TABLE "account_quotas" ADD COLUMN "limits" jsonb;--> statement-breakpoint
ALTER TABLE "account_quotas" ADD COLUMN "extra_usage" jsonb;