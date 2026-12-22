CREATE TABLE "account_switches" (
	"machine_id" uuid NOT NULL,
	"provider" text NOT NULL,
	"at" timestamp with time zone NOT NULL,
	"from_account" text,
	"to_account" text NOT NULL,
	"reason" text NOT NULL,
	CONSTRAINT "account_switches_machine_id_provider_at_pk" PRIMARY KEY("machine_id","provider","at")
);
--> statement-breakpoint
CREATE TABLE "quota_episodes" (
	"provider" text PRIMARY KEY NOT NULL,
	"state" jsonb NOT NULL,
	"pending" uuid[] NOT NULL
);
--> statement-breakpoint
ALTER TABLE "account_switches" ADD CONSTRAINT "account_switches_machine_id_machines_id_fk" FOREIGN KEY ("machine_id") REFERENCES "public"."machines"("id") ON DELETE cascade ON UPDATE no action;