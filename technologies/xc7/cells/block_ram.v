typedef enum logic [1:0] {NO_CHANGE, WRITE_FIRST, READ_FIRST} write_mode_t;

/// Block RAM with two ports that read and write.
module \$block_ram #(
	parameter SIZE = 15, WIDTH = 36, START_A = 0, START_B = 0,
	localparam LANES = (WIDTH + 8) / 9, LANE = WIDTH / LANES,
	localparam ADDRESS = SIZE - $clog2(WIDTH + 1) + 1, CASCADED = SIZE == 16,
	parameter [(WIDTH << ADDRESS)-1:0] CONTENTS = 0
) (
	input [WIDTH-1:0] UNKNOWN,
	input write_mode_t WRITE_MODE_A,
	input CLK_A, EN_A, RST_A,
	input [ADDRESS-1:0] ADDR_A,
	input [LANES-1:0] WE_A,
	input [WIDTH-1:0] WD_A, RESET_A,
	output reg [WIDTH-1:0] RD_A,
	input write_mode_t WRITE_MODE_B,
	input CLK_B, EN_B, RST_B,
	input [ADDRESS-1:0] ADDR_B,
	input [LANES-1:0] WE_B,
	input [WIDTH-1:0] WD_B, RESET_B,
	output reg [WIDTH-1:0] RD_B
);
	reg [WIDTH-1:0] words [2**ADDRESS-1:0];
	initial words = {>>{CONTENTS}};
	wire meets = ADDR_A == ADDR_B;
	initial RD_A = START_A;
	initial RD_B = START_B;
	always @(posedge CLK_A) if (EN_A) begin
		for (int i = 0; i < LANES; i = i + 1)
			if (WE_A[i]) words[ADDR_A][i * LANE +: LANE] <= WD_A[i * LANE +: LANE];
		if (RST_A) RD_A <= RESET_A;
		else if (WRITE_MODE_A != NO_CHANGE || CASCADED || !WE_A)
			for (int i = 0; i < LANES; i = i + 1)
				if (WE_A[i] && WRITE_MODE_A == WRITE_FIRST)
					RD_A[i * LANE +: LANE] <= WD_A[i * LANE +: LANE];
				else if (WE_A[i] && WRITE_MODE_A == NO_CHANGE || meets && EN_B && WE_B[i] && WRITE_MODE_B != READ_FIRST)
					RD_A[i * LANE +: LANE] <= UNKNOWN[i * LANE +: LANE];
				else RD_A[i * LANE +: LANE] <= words[ADDR_A][i * LANE +: LANE];
	end
	always @(posedge CLK_B) if (EN_B) begin
		for (int i = 0; i < LANES; i = i + 1)
			if (WE_B[i]) words[ADDR_B][i * LANE +: LANE] <= WD_B[i * LANE +: LANE];
		if (RST_B) RD_B <= RESET_B;
		else if (WRITE_MODE_B != NO_CHANGE || CASCADED || !WE_B)
			for (int i = 0; i < LANES; i = i + 1)
				if (WE_B[i] && WRITE_MODE_B == WRITE_FIRST)
					RD_B[i * LANE +: LANE] <= WD_B[i * LANE +: LANE];
				else if (WE_B[i] && WRITE_MODE_B == NO_CHANGE || meets && EN_A && WE_A[i] && WRITE_MODE_A != READ_FIRST)
					RD_B[i * LANE +: LANE] <= UNKNOWN[i * LANE +: LANE];
				else RD_B[i * LANE +: LANE] <= words[ADDR_B][i * LANE +: LANE];
	end
endmodule
