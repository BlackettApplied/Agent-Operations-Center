ALTER TABLE "account_quotas" ADD COLUMN "collector_id" uuid;--> statement-breakpoint
ALTER TABLE "account_quotas" ADD COLUMN "collector_since" timestamp with time zone;--> statement-breakpoint
ALTER TABLE "account_quotas" ADD COLUMN "collected_at" timestamp with time zone;--> statement-breakpoint
ALTER TABLE "account_quotas" ADD COLUMN "login_expires_at" timestamp with time zone;--> statement-breakpoint
ALTER TABLE "account_quotas" ADD COLUMN "signed_out" boolean DEFAULT false NOT NULL;--> statement-breakpoint
ALTER TABLE "machines" ADD COLUMN "role" text DEFAULT 'machine' NOT NULL;--> statement-breakpoint
ALTER TABLE "account_quotas" ADD CONSTRAINT "account_quotas_collector_id_machines_id_fk" FOREIGN KEY ("collector_id") REFERENCES "public"."machines"("id") ON DELETE set null ON UPDATE no action;