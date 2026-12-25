/// Block RAM with a port that writes and a port that reads. A read of the word that is
/// being written finds an unknown value.
module \$block_ram #(
	parameter WIDTH = 16, LANE = 1,
	localparam ADDRESS = 12 - $clog2(WIDTH)
) (
	input [WIDTH-1:0] UNKNOWN,
	input CLK_W,
	input [WIDTH/LANE-1:0] WE,
	input [ADDRESS-1:0] ADDR_W,
	input [WIDTH-1:0] WD,
	input CLK_R, EN_R,
	input [ADDRESS-1:0] ADDR_R,
	output reg [WIDTH-1:0] RD
);
	reg [WIDTH-1:0] words [0:2**ADDRESS-1];
	always @(posedge CLK_W)
		for (int i = 0; i < WIDTH / LANE; i = i + 1)
			if (WE[i]) words[ADDR_W][i * LANE +: LANE] <= WD[i * LANE +: LANE];
	always @(posedge CLK_R)
		if (EN_R) RD <= WE && ADDR_W == ADDR_R ? UNKNOWN : words[ADDR_R];
endmodule
