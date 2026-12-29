CREATE TABLE "workspace_names" (
	"kind" text NOT NULL,
	"key" text NOT NULL,
	"name" text NOT NULL,
	"updated_at" timestamp with time zone DEFAULT now() NOT NULL,
	CONSTRAINT "workspace_names_kind_key_pk" PRIMARY KEY("kind","key")
);
--> statement-breakpoint
ALTER TABLE "agent_sessions" ADD COLUMN "label_project" text;--> statement-breakpoint
ALTER TABLE "agent_sessions" ADD COLUMN "label_task" text;--> statement-breakpoint
CREATE INDEX "idx_telemetry_events_context" ON "telemetry_events" USING btree ("received_at") WHERE "telemetry_events"."event_type" = 'session.context';