ALTER TABLE "account_quota_minutes" ADD COLUMN "full" boolean;--> statement-breakpoint
ALTER TABLE "account_quotas" ADD COLUMN "plan_since" timestamp with time zone;--> statement-breakpoint
ALTER TABLE "account_quotas" ADD COLUMN "plan_at" timestamp with time zone;--> statement-breakpoint
ALTER TABLE "account_switches" ADD COLUMN "received_at" timestamp with time zone DEFAULT now() NOT NULL;--> statement-breakpoint
ALTER TABLE "quota_decisions" ADD COLUMN "machine_id" uuid;--> statement-breakpoint
ALTER TABLE "quota_decisions" ADD COLUMN "outcome" text;--> statement-breakpoint
ALTER TABLE "quota_decisions" ADD CONSTRAINT "quota_decisions_machine_id_machines_id_fk" FOREIGN KEY ("machine_id") REFERENCES "public"."machines"("id") ON DELETE cascade ON UPDATE no action;--> statement-breakpoint
UPDATE "account_switches" SET "received_at" = least("at", now());
