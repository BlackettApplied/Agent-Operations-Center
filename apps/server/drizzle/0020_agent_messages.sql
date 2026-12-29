CREATE TABLE "messages" (
	"id" uuid PRIMARY KEY DEFAULT gen_random_uuid() NOT NULL,
	"kind" text NOT NULL,
	"from_session_id" uuid,
	"from_title" text,
	"from_machine" text,
	"to_session_id" uuid NOT NULL,
	"to_machine_id" uuid NOT NULL,
	"to_title" text NOT NULL,
	"body" text NOT NULL,
	"text" text NOT NULL,
	"streak" integer,
	"status" text DEFAULT 'queued' NOT NULL,
	"error" text,
	"created_at" timestamp with time zone DEFAULT now() NOT NULL,
	"sent_at" timestamp with time zone,
	"settled_at" timestamp with time zone
);
--> statement-breakpoint
ALTER TABLE "agent_sessions" ADD COLUMN "org" text;--> statement-breakpoint
ALTER TABLE "agent_sessions" ADD COLUMN "stuck_check_ins" integer;--> statement-breakpoint
ALTER TABLE "machines" ADD COLUMN "disk_warned" jsonb DEFAULT '{}'::jsonb NOT NULL;--> statement-breakpoint
ALTER TABLE "messages" ADD CONSTRAINT "messages_from_session_id_agent_sessions_id_fk" FOREIGN KEY ("from_session_id") REFERENCES "public"."agent_sessions"("id") ON DELETE set null ON UPDATE no action;--> statement-breakpoint
ALTER TABLE "messages" ADD CONSTRAINT "messages_to_session_id_agent_sessions_id_fk" FOREIGN KEY ("to_session_id") REFERENCES "public"."agent_sessions"("id") ON DELETE cascade ON UPDATE no action;--> statement-breakpoint
ALTER TABLE "messages" ADD CONSTRAINT "messages_to_machine_id_machines_id_fk" FOREIGN KEY ("to_machine_id") REFERENCES "public"."machines"("id") ON DELETE cascade ON UPDATE no action;--> statement-breakpoint
CREATE INDEX "idx_messages_machine_status" ON "messages" USING btree ("to_machine_id","status");--> statement-breakpoint
CREATE INDEX "idx_messages_to_session" ON "messages" USING btree ("to_session_id","created_at");--> statement-breakpoint
CREATE INDEX "idx_messages_from_session" ON "messages" USING btree ("from_session_id","created_at");--> statement-breakpoint
CREATE INDEX "idx_messages_created" ON "messages" USING btree ("created_at");