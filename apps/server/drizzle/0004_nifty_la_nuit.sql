ALTER TABLE "agent_sessions" ADD COLUMN "title" text;--> statement-breakpoint
ALTER TABLE "agent_sessions" ADD COLUMN "first_prompt" text;--> statement-breakpoint
ALTER TABLE "agent_sessions" ADD COLUMN "last_prompt" text;--> statement-breakpoint
ALTER TABLE "agent_sessions" ADD COLUMN "last_message" text;