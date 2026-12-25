module \$latch (
	input INVERTED,
	input E, D,
	output reg Q
);
	wire open = INVERTED ? ~E : E;
	always @(*)
		if (open) Q = D;
endmodule
