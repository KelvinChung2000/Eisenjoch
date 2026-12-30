module \$flip_flop (
	input RESET,
	input CLK, EN, RST, D,
	output reg Q
);
	initial Q = 0;
	always @(posedge CLK)
		if (EN)
			if (RST) Q <= RESET;
			else Q <= D;
endmodule
