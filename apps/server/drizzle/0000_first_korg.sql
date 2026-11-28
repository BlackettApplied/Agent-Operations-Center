CREATE TABLE "agent_sessions" (
	"id" uuid PRIMARY KEY DEFAULT gen_random_uuid() NOT NULL,
	"machine_id" uuid NOT NULL,
	"provider" text NOT NULL,
	"provider_session_id" text NOT NULL,
	"project" text NOT NULL,
	"branch" text,
	"host_app" text DEFAULT 'unknown' NOT NULL,
	"state" text DEFAULT 'working' NOT NULL,
	"state_since" timestamp with time zone DEFAULT now() NOT NULL,
	"turn_id" text,
	"turn_started_at" timestamp with time zone,
	"last_event_at" timestamp with time zone,
	"ended_at" timestamp with time zone,
	"confidence" text DEFAULT 'confirmed' NOT NULL,
	"subagents_active" integer DEFAULT 0 NOT NULL,
	"coverage" text DEFAULT 'full' NOT NULL,
	"evidence" jsonb DEFAULT '[]'::jsonb NOT NULL,
	"facts" jsonb DEFAULT '[]'::jsonb NOT NULL,
	"last_stream_id" text,
	"last_seq" bigint,
	"created_at" timestamp with time zone DEFAULT now() NOT NULL,
	"updated_at" timestamp with time zone DEFAULT now() NOT NULL
);
--> statement-breakpoint
CREATE TABLE "conditions" (
	"id" uuid PRIMARY KEY DEFAULT gen_random_uuid() NOT NULL,
	"machine_id" uuid NOT NULL,
	"session_id" uuid,
	"dedupe_key" text NOT NULL,
	"kind" text NOT NULL,
	"tier" text NOT NULL,
	"status" text DEFAULT 'open' NOT NULL,
	"title" text NOT NULL,
	"detail" text,
	"tool_name" text,
	"confidence" text DEFAULT 'confirmed' NOT NULL,
	"source_label" text NOT NULL,
	"clears_on" text,
	"evidence" jsonb DEFAULT '[]'::jsonb NOT NULL,
	"since" timestamp with time zone NOT NULL,
	"acknowledged_at" timestamp with time zone,
	"resolved_at" timestamp with time zone,
	"resolved_by_event_id" text,
	"resolution_outcome" text,
	"high_water_stream_id" text NOT NULL,
	"high_water_seq" bigint NOT NULL,
	"created_at" timestamp with time zone DEFAULT now() NOT NULL,
	"updated_at" timestamp with time zone DEFAULT now() NOT NULL
);
--> statement-breakpoint
CREATE TABLE "enrollment_requests" (
	"id" uuid PRIMARY KEY DEFAULT gen_random_uuid() NOT NULL,
	"installation_id" text NOT NULL,
	"pubkey" text NOT NULL,
	"key_fingerprint" text NOT NULL,
	"challenge" text NOT NULL,
	"challenge_expires_at" timestamp with time zone NOT NULL,
	"verification_code" text NOT NULL,
	"status" text DEFAULT 'pending' NOT NULL,
	"claimed_hostname" text NOT NULL,
	"claimed_os" text NOT NULL,
	"claimed_inventory" jsonb NOT NULL,
	"expires_at" timestamp with time zone NOT NULL,
	"decided_by_user_id" uuid,
	"decided_at" timestamp with time zone,
	"created_at" timestamp with time zone DEFAULT now() NOT NULL,
	"updated_at" timestamp with time zone DEFAULT now() NOT NULL,
	CONSTRAINT "enrollment_requests_challenge_unique" UNIQUE("challenge")
);
--> statement-breakpoint
CREATE TABLE "machines" (
	"id" uuid PRIMARY KEY DEFAULT gen_random_uuid() NOT NULL,
	"alias" text NOT NULL,
	"hostname" text,
	"os" text NOT NULL,
	"os_version" text,
	"arch" text,
	"observer_version" text,
	"rustdesk_id" text,
	"connectivity" text DEFAULT 'unreachable' NOT NULL,
	"last_heartbeat_at" timestamp with time zone,
	"last_snapshot_at" timestamp with time zone,
	"last_stream_id" text,
	"reconciled_through_seq" bigint,
	"latest_snapshot" jsonb,
	"created_at" timestamp with time zone DEFAULT now() NOT NULL,
	"updated_at" timestamp with time zone DEFAULT now() NOT NULL
);
--> statement-breakpoint
CREATE TABLE "observer_registrations" (
	"id" uuid PRIMARY KEY DEFAULT gen_random_uuid() NOT NULL,
	"machine_id" uuid NOT NULL,
	"enrollment_request_id" uuid,
	"installation_id" text NOT NULL,
	"pubkey" text NOT NULL,
	"key_fingerprint" text NOT NULL,
	"status" text DEFAULT 'approved' NOT NULL,
	"approved_by_user_id" uuid,
	"approved_at" timestamp with time zone DEFAULT now() NOT NULL,
	"revoked_at" timestamp with time zone,
	"last_seen_at" timestamp with time zone,
	"created_at" timestamp with time zone DEFAULT now() NOT NULL,
	"updated_at" timestamp with time zone DEFAULT now() NOT NULL,
	CONSTRAINT "observer_registrations_pubkey_unique" UNIQUE("pubkey"),
	CONSTRAINT "observer_registrations_key_fingerprint_unique" UNIQUE("key_fingerprint")
);
--> statement-breakpoint
CREATE TABLE "telemetry_events" (
	"id" uuid PRIMARY KEY DEFAULT gen_random_uuid() NOT NULL,
	"registration_id" uuid NOT NULL,
	"machine_id" uuid NOT NULL,
	"event_id" text NOT NULL,
	"stream_id" text NOT NULL,
	"seq" bigint NOT NULL,
	"event_type" text NOT NULL,
	"occurred_at" timestamp with time zone NOT NULL,
	"received_at" timestamp with time zone DEFAULT now() NOT NULL,
	"envelope" jsonb NOT NULL
);
--> statement-breakpoint
CREATE TABLE "users" (
	"id" uuid PRIMARY KEY DEFAULT gen_random_uuid() NOT NULL,
	"username" text NOT NULL,
	"password_hash" text NOT NULL,
	"created_at" timestamp with time zone DEFAULT now() NOT NULL,
	"updated_at" timestamp with time zone DEFAULT now() NOT NULL,
	CONSTRAINT "users_username_unique" UNIQUE("username")
);
--> statement-breakpoint
CREATE TABLE "web_sessions" (
	"id" uuid PRIMARY KEY DEFAULT gen_random_uuid() NOT NULL,
	"user_id" uuid NOT NULL,
	"token_hash" text NOT NULL,
	"expires_at" timestamp with time zone NOT NULL,
	"created_at" timestamp with time zone DEFAULT now() NOT NULL,
	CONSTRAINT "web_sessions_token_hash_unique" UNIQUE("token_hash")
);
--> statement-breakpoint
ALTER TABLE "agent_sessions" ADD CONSTRAINT "agent_sessions_machine_id_machines_id_fk" FOREIGN KEY ("machine_id") REFERENCES "public"."machines"("id") ON DELETE cascade ON UPDATE no action;--> statement-breakpoint
ALTER TABLE "conditions" ADD CONSTRAINT "conditions_machine_id_machines_id_fk" FOREIGN KEY ("machine_id") REFERENCES "public"."machines"("id") ON DELETE cascade ON UPDATE no action;--> statement-breakpoint
ALTER TABLE "conditions" ADD CONSTRAINT "conditions_session_id_agent_sessions_id_fk" FOREIGN KEY ("session_id") REFERENCES "public"."agent_sessions"("id") ON DELETE cascade ON UPDATE no action;--> statement-breakpoint
ALTER TABLE "enrollment_requests" ADD CONSTRAINT "enrollment_requests_decided_by_user_id_users_id_fk" FOREIGN KEY ("decided_by_user_id") REFERENCES "public"."users"("id") ON DELETE set null ON UPDATE no action;--> statement-breakpoint
ALTER TABLE "observer_registrations" ADD CONSTRAINT "observer_registrations_machine_id_machines_id_fk" FOREIGN KEY ("machine_id") REFERENCES "public"."machines"("id") ON DELETE cascade ON UPDATE no action;--> statement-breakpoint
ALTER TABLE "observer_registrations" ADD CONSTRAINT "observer_registrations_enrollment_request_id_enrollment_requests_id_fk" FOREIGN KEY ("enrollment_request_id") REFERENCES "public"."enrollment_requests"("id") ON DELETE set null ON UPDATE no action;--> statement-breakpoint
ALTER TABLE "observer_registrations" ADD CONSTRAINT "observer_registrations_approved_by_user_id_users_id_fk" FOREIGN KEY ("approved_by_user_id") REFERENCES "public"."users"("id") ON DELETE set null ON UPDATE no action;--> statement-breakpoint
ALTER TABLE "telemetry_events" ADD CONSTRAINT "telemetry_events_registration_id_observer_registrations_id_fk" FOREIGN KEY ("registration_id") REFERENCES "public"."observer_registrations"("id") ON DELETE cascade ON UPDATE no action;--> statement-breakpoint
ALTER TABLE "telemetry_events" ADD CONSTRAINT "telemetry_events_machine_id_machines_id_fk" FOREIGN KEY ("machine_id") REFERENCES "public"."machines"("id") ON DELETE cascade ON UPDATE no action;--> statement-breakpoint
ALTER TABLE "web_sessions" ADD CONSTRAINT "web_sessions_user_id_users_id_fk" FOREIGN KEY ("user_id") REFERENCES "public"."users"("id") ON DELETE cascade ON UPDATE no action;--> statement-breakpoint
CREATE UNIQUE INDEX "uq_agent_sessions_machine_provider_session" ON "agent_sessions" USING btree ("machine_id","provider","provider_session_id");--> statement-breakpoint
CREATE INDEX "idx_agent_sessions_state" ON "agent_sessions" USING btree ("state");--> statement-breakpoint
CREATE INDEX "idx_agent_sessions_machine_id" ON "agent_sessions" USING btree ("machine_id");--> statement-breakpoint
CREATE UNIQUE INDEX "uq_conditions_machine_dedupe" ON "conditions" USING btree ("machine_id","dedupe_key");--> statement-breakpoint
CREATE INDEX "idx_conditions_status_tier_since" ON "conditions" USING btree ("status","tier","since");--> statement-breakpoint
CREATE INDEX "idx_conditions_session_status" ON "conditions" USING btree ("session_id","status");--> statement-breakpoint
CREATE INDEX "idx_enrollment_requests_status" ON "enrollment_requests" USING btree ("status");--> statement-breakpoint
CREATE INDEX "idx_enrollment_requests_install_key" ON "enrollment_requests" USING btree ("installation_id","key_fingerprint");--> statement-breakpoint
CREATE INDEX "idx_machines_connectivity" ON "machines" USING btree ("connectivity");--> statement-breakpoint
CREATE INDEX "idx_observer_registrations_machine_id" ON "observer_registrations" USING btree ("machine_id");--> statement-breakpoint
CREATE INDEX "idx_observer_registrations_status" ON "observer_registrations" USING btree ("status");--> statement-breakpoint
CREATE UNIQUE INDEX "uq_telemetry_events_reg_event" ON "telemetry_events" USING btree ("registration_id","event_id");--> statement-breakpoint
CREATE INDEX "idx_telemetry_events_machine_received" ON "telemetry_events" USING btree ("machine_id","received_at");--> statement-breakpoint
CREATE INDEX "idx_telemetry_events_stream_seq" ON "telemetry_events" USING btree ("registration_id","stream_id","seq");--> statement-breakpoint
CREATE INDEX "idx_web_sessions_user_id" ON "web_sessions" USING btree ("user_id");--> statement-breakpoint
CREATE INDEX "idx_web_sessions_expires_at" ON "web_sessions" USING btree ("expires_at");