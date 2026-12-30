/// Block RAM in its widest shape, with a port that writes and a port that reads.
module \$block_ram_simple_dual #(
	parameter SIZE = 15, WIDTH = 72, START = 0,
	localparam LANES = WIDTH / 9, ADDRESS = 9,
	parameter [(WIDTH << ADDRESS)-1:0] CONTENTS = 0
) (
	input [WIDTH-1:0] UNKNOWN,
	input READ_FIRST,
	input CLK_W, EN_W,
	input [ADDRESS-1:0] ADDR_W,
	input [LANES-1:0] WE,
	input [WIDTH-1:0] WD,
	input CLK_R, EN_R, RST,
	input [ADDRESS-1:0] ADDR_R,
	input [WIDTH-1:0] RESET,
	output reg [WIDTH-1:0] RD
);
	reg [WIDTH-1:0] words [2**ADDRESS-1:0];
	initial words = {>>{CONTENTS}};
	initial RD = START;
	always @(posedge CLK_W) if (EN_W)
		for (int i = 0; i < LANES; i = i + 1)
			if (WE[i]) words[ADDR_W][i * 9 +: 9] <= WD[i * 9 +: 9];
	always @(posedge CLK_R) if (EN_R)
		if (RST) RD <= RESET;
		else for (int i = 0; i < LANES; i = i + 1)
			if (!READ_FIRST && EN_W && WE[i] && ADDR_W == ADDR_R) RD[i * 9 +: 9] <= UNKNOWN[i * 9 +: 9];
			else RD[i * 9 +: 9] <= words[ADDR_R][i * 9 +: 9];
endmodule
