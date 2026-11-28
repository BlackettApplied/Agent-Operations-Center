CREATE TABLE "fleet_metric_minutes" (
	"bucket_at" timestamp with time zone PRIMARY KEY NOT NULL,
	"samples" integer DEFAULT 0 NOT NULL,
	"working_sum" integer DEFAULT 0 NOT NULL,
	"working_max" integer DEFAULT 0 NOT NULL,
	"waiting_sum" integer DEFAULT 0 NOT NULL,
	"waiting_max" integer DEFAULT 0 NOT NULL
);
--> statement-breakpoint
ALTER TABLE "machine_metric_minutes" ADD COLUMN "busy_cpu_n" integer DEFAULT 0 NOT NULL;--> statement-breakpoint
ALTER TABLE "machine_metric_minutes" ADD COLUMN "busy_mem_n" integer DEFAULT 0 NOT NULL;--> statement-breakpoint
ALTER TABLE "machine_metric_minutes" ADD COLUMN "busy_gpu_n" integer DEFAULT 0 NOT NULL;--> statement-breakpoint
ALTER TABLE "machines" ADD COLUMN "metrics_since" timestamp with time zone;