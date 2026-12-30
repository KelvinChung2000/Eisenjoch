module \$shift_register #(
	parameter DEPTH = 32,
	parameter [DEPTH-1:0] START = 0
) (
	input FALLING,
	input CLK, EN, D,
	input [$clog2(DEPTH)-1:0] TAP,
	output Q, LAST
);
	wire clock = FALLING ? ~CLK : CLK;
	reg [DEPTH-1:0] stages = START;
	always @(posedge clock)
		if (EN) stages <= {stages[DEPTH-2:0], D};
	assign Q = stages[TAP];
	assign LAST = stages[DEPTH-1];
endmodule
