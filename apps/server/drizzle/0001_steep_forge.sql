CREATE TABLE "condition_tombstones" (
	"id" uuid PRIMARY KEY DEFAULT gen_random_uuid() NOT NULL,
	"machine_id" uuid NOT NULL,
	"dedupe_key" text NOT NULL,
	"high_water_stream_id" text NOT NULL,
	"high_water_seq" bigint NOT NULL,
	"resolved_at" timestamp with time zone NOT NULL,
	"resolved_by_event_id" text,
	"resolution_outcome" text NOT NULL,
	"updated_at" timestamp with time zone DEFAULT now() NOT NULL
);
--> statement-breakpoint
ALTER TABLE "agent_sessions" ADD COLUMN "attended" boolean DEFAULT true NOT NULL;--> statement-breakpoint
ALTER TABLE "condition_tombstones" ADD CONSTRAINT "condition_tombstones_machine_id_machines_id_fk" FOREIGN KEY ("machine_id") REFERENCES "public"."machines"("id") ON DELETE cascade ON UPDATE no action;--> statement-breakpoint
CREATE UNIQUE INDEX "uq_condition_tombstones_machine_key" ON "condition_tombstones" USING btree ("machine_id","dedupe_key");