module \$shift_register_16 #(
	parameter [15:0] START = 0
) (
	input FALLING,
	input CLK, EN, D,
	input [3:0] TAP,
	output Q
);
	wire clock = FALLING ? ~CLK : CLK;
	reg [15:0] stages = START;
	always @(posedge clock)
		if (EN) stages <= {stages[14:0], D};
	assign Q = stages[TAP];
endmodule
